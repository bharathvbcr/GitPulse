// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the host answers, with the field names of the Rust types behind the
//! commands in `src-tauri/src`. Fields no view here reads are left out of the
//! largest types, and each such type says so.

use serde::{Deserialize, Serialize};

/// `harness::PolicyVerdict`, without the grant and ticket fields.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PolicyVerdict {
    pub checked: bool,
    pub rule: String,
    pub reason: String,
    pub detail: String,
    pub degraded: Vec<String>,
}

/// `commands::policy::Guarded`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Guarded<T> {
    pub policy: PolicyVerdict,
    pub output: T,
}

impl<T> From<T> for Guarded<T> {
    fn from(output: T) -> Self {
        Self {
            policy: PolicyVerdict::default(),
            output,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DiffLineType {
    Context,
    Addition,
    Deletion,
}

/// `diff::patch_builder::UnifiedDiffLine`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnifiedDiffLine {
    pub line_type: DiffLineType,
    #[serde(default)]
    pub old_line_no: Option<u32>,
    #[serde(default)]
    pub new_line_no: Option<u32>,
    pub content: String,
    pub is_selected: bool,
    #[serde(default)]
    pub no_newline: bool,
}

/// `diff::patch_builder::UnifiedDiffHunk`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnifiedDiffHunk {
    pub old_start: u32,
    pub old_lines: u32,
    pub new_start: u32,
    pub new_lines: u32,
    pub header: String,
    pub lines: Vec<UnifiedDiffLine>,
}

/// `diff::patch_builder::FilePatch`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilePatch {
    pub old_path: String,
    pub new_path: String,
    pub hunks: Vec<UnifiedDiffHunk>,
}

/// `engine::git_reader::DiffPayload`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffPayload {
    pub text: String,
    pub truncated: bool,
    #[serde(default)]
    pub truncation_reason: Option<String>,
}

/// `engine::git_reader::FileStatus`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileStatus {
    pub path: String,
    pub old_path: Option<String>,
    pub status_code: String,
    pub is_staged: bool,
    pub is_conflicted: bool,
    pub additions: usize,
    pub deletions: usize,
    pub staged_additions: Option<usize>,
    pub staged_deletions: Option<usize>,
    pub unstaged_additions: Option<usize>,
    pub unstaged_deletions: Option<usize>,
    pub warnings: Vec<String>,
}

/// `engine::git_reader::CommitFileChange`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitFileChange {
    pub path: String,
    pub status_code: String,
    pub additions: usize,
    pub deletions: usize,
}

/// `engine::git_reader::CommitDetails`, without the people and the message.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CommitDetails {
    pub id: String,
    pub parent_ids: Vec<String>,
    pub summary: String,
    pub changed_files: Vec<CommitFileChange>,
    /// How many files there are, when `changed_files` was cut.
    pub files_total_count: Option<usize>,
    pub files_list_truncated: bool,
    /// Why the line counts are partial, when they are.
    pub numstat_truncation_reason: Option<String>,
}

/// `engine::git_reader::CompareFiles`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CompareFiles {
    pub files: Vec<CommitFileChange>,
    pub truncated: bool,
    pub truncation_reason: Option<String>,
}

/// `engine::git_reader::CommitBody`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitBody {
    pub commit_id: String,
    pub body: String,
}

/// `engine::git_reader::CommitNote`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitNote {
    pub commit_id: String,
    pub note: Option<String>,
}

/// `engine::git_reader::FileBlob`, without the stamps the editor saves with.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileBlob {
    pub path: String,
    pub is_binary: bool,
    pub is_image: bool,
    pub mime: String,
    pub text: Option<String>,
    pub base64: Option<String>,
    pub invalid_utf8_bytes: usize,
}

/// `engine::discard::DiscardKind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscardKind {
    Modified,
    Deleted,
    New,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscardFile {
    pub path: String,
    pub kind: DiscardKind,
    /// What the file held when it was listed. Discarding checks it again.
    pub token: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftFile {
    pub path: String,
    pub reason: String,
}

/// `engine::discard::DiscardPlan`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscardPlan {
    pub checkout: String,
    pub files: Vec<DiscardFile>,
    pub left: Vec<LeftFile>,
}

/// `engine::discard::ShownFile`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShownFile {
    pub path: String,
    pub token: String,
}

/// `engine::discard::Discarded`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Discarded {
    pub discarded: usize,
    pub new_files: usize,
    pub stash_message: String,
    pub stash_oid: Option<String>,
    pub holds_staged: bool,
    /// `None`: Git could not be asked what is still changed.
    pub remaining: Option<Vec<String>>,
}

/// `engine::stash::StashEntry`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StashEntry {
    pub index: usize,
    pub selector: String,
    pub oid: String,
    pub subject: String,
    pub message: String,
    pub branch: Option<String>,
    pub timestamp: i64,
}

/// `engine::stash::StashList`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StashList {
    pub entries: Vec<StashEntry>,
    pub truncated: bool,
}

/// `engine::turns::Omissions`: what a snapshot left out.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnCheckpointList {
    pub key: String,
    pub entries: Vec<TurnCheckpointSummary>,
    pub total: usize,
    pub truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnCheckpointDiff {
    pub id: String,
    pub against: Option<String>,
    pub base_commit: String,
    pub commit: String,
    pub patch: String,
    pub truncated: bool,
    pub redacted: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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

/// What restoring a snapshot did. The command answers the second with an error
/// of kind `restore_would_overwrite`; the adapter tells it apart by that kind,
/// never by its words.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestoreAnswer {
    Restored(TurnCheckpointRestore),
    /// Nothing was changed: there are uncommitted changes to lose.
    WouldOverwrite(String),
}

/// `commands::app::TurnCheckpointSettingsView`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnCheckpointSettingsView {
    pub enabled: bool,
    pub supported: bool,
    pub direct: bool,
    pub mavi: bool,
}

/// `engine::lfs::RepoTaskProgressEvent`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RepoTaskProgressEvent {
    pub operation_id: String,
    pub kind: String,
    pub phase: String,
    pub percent: Option<u8>,
    pub bytes_done: Option<u64>,
    pub bytes_total: Option<u64>,
    pub files_done: Option<u32>,
    pub files_total: Option<u32>,
    pub message: String,
    pub done: bool,
    pub cancelled: bool,
}

/// `engine::lfs::LfsObjectPreview`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LfsObjectPreview {
    pub oid: String,
    pub downloaded: bool,
    pub size_bytes: Option<u64>,
    pub oversize: bool,
    pub max_bytes: u64,
    pub blob: Option<FileBlob>,
}

/// `ai::review::ReviewTarget`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReviewTarget {
    WorkingTree,
    Commit { commit_id: String },
    Range { base: String, head: String },
    PullRequest { number: u64, head_oid: String },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiReviewSeverity {
    Critical,
    High,
    #[default]
    Medium,
    Low,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiReviewAnchor {
    Line,
    File,
    #[default]
    General,
}

/// `ai::review::AiReviewFinding`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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

/// `ai::AiGeneration`, without the token budget.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiGeneration {
    pub text: String,
    pub model: String,
    pub truncated: bool,
    pub diff_truncated: bool,
    pub warnings: Vec<String>,
}

/// `ai::review::AiReview`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiReview {
    pub summary: String,
    pub findings: Vec<AiReviewFinding>,
    pub generation: AiGeneration,
    pub skipped_files: Vec<String>,
    pub skipped_total: usize,
    pub unparsed: bool,
}

/// What `deriveAiReadiness` in `harnessStore.ts` makes of `cmd_ai_status` and
/// the stored Claude key. The adapter makes it, so a view never sees either.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiReadiness {
    pub ready: bool,
    /// The Claude API answers, not a model server on this machine.
    pub cloud: bool,
    /// The app's own client for a local model carries the request, not Manvi.
    pub loopback: bool,
    pub model: String,
    /// Why it is not ready.
    pub reason: String,
}

/// `engine::provenance::VerificationNote`, without the details.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VerificationNote {
    pub verdict: String,
    pub verified_at: i64,
    pub checked_by: String,
}

/// `engine::provenance::SessionEpisodeNote`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionEpisodeNote {
    pub session_id: String,
    pub actor_kind: String,
    pub summary: Option<String>,
    pub attribution: Option<String>,
    pub window_ms: Option<u64>,
}

/// `engine::provenance::ProvenanceFreshness`, without the fields that place
/// the commit on the base.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProvenanceFreshness {
    pub commit_sha: String,
    /// How far the base moved since; `None` when that was not measured.
    pub distance: Option<u32>,
    pub confidence: Option<f32>,
    pub unmeasured_reason: String,
    pub notes_readable: bool,
    pub verified: bool,
    pub verification: Option<VerificationNote>,
    pub session: Option<SessionEpisodeNote>,
    pub session_basis: String,
    pub session_ambiguous: bool,
    pub merge_base: Option<String>,
}

/// `commands::inspect::SyntaxHighlightSpan`, counted in UTF-16 units.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyntaxHighlightSpan {
    pub start: u32,
    pub end: u32,
    pub kind: String,
}

/// `graph::lane_solver::LaneConnection`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneConnection {
    pub from_lane: u32,
    pub to_lane: u32,
    pub to_row_offset: u32,
    pub is_merge: bool,
    pub color_index: u32,
    /// The parent is outside the loaded window, so the line stops.
    pub is_dangling: bool,
}

/// `graph::lane_solver::VisualCommitRow`, without the folded-run fields, which
/// this view never asks for.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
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
    pub is_mainline: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefKind {
    Local,
    Remote,
    Tag,
    Head,
    #[default]
    Other,
}

/// `graph::refs::RefDecoration`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefDecoration {
    pub name: String,
    pub kind: RefKind,
    pub commit_id: String,
    pub is_head: bool,
    #[serde(default)]
    pub remote: Option<String>,
}

/// `graph::assemble::CommitGraphPayload`, without the viewport fields.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CommitGraphPayload {
    pub rows: Vec<VisualCommitRow>,
    pub head_id: Option<String>,
    pub refs: Vec<RefDecoration>,
    pub has_more: bool,
    pub warnings: Vec<String>,
    pub notices: Vec<String>,
    pub graph_token: Option<String>,
}

/// `codeintel::CodeintelFileSymbol`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeintelFileSymbol {
    pub symbol_name: String,
    pub qualified_name: String,
    pub kind: String,
    pub span_start_line: u32,
    pub span_end_line: u32,
}

/// `codeintel::CodeintelFileSymbols`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CodeintelFileSymbols {
    pub available: bool,
    pub reason: Option<String>,
    pub file_path: String,
    pub requested_head_sha: String,
    pub generation_head_sha: Option<String>,
    /// Must be set before the spans are joined to a diff.
    pub head_matches: bool,
    pub items: Vec<CodeintelFileSymbol>,
    pub total: u32,
    pub shown: u32,
    pub truncated: bool,
}

/// `codeintel::CodeintelEdge`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CodeintelEdge {
    pub source_file: String,
    pub target_file: String,
    pub source_symbol: String,
    pub target_symbol: String,
    pub confidence: f32,
}

/// `codeintel::CodeintelRungHistogram`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeintelRungHistogram {
    pub deterministic: usize,
    pub high: usize,
    pub speculative: usize,
    pub filtered_out: usize,
}

/// `codeintel::CodeintelResponse`, without freshness and scope.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CodeintelResponse<T> {
    pub available: bool,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default = "Vec::new")]
    pub items: Vec<T>,
    pub total: u32,
    pub shown: u32,
    pub truncated: bool,
    #[serde(default)]
    pub walk_incomplete: Option<String>,
    #[serde(default)]
    pub rungs: Option<CodeintelRungHistogram>,
}

/// `codeintel::CodeintelNeighbors`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CodeintelNeighbors {
    pub target: String,
    pub callers: CodeintelResponse<CodeintelEdge>,
    pub callees: CodeintelResponse<CodeintelEdge>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CodeintelBlastLayer {
    pub depth: u32,
    pub nodes: Vec<String>,
    pub node_count: u32,
    pub nodes_omitted: u32,
    #[serde(default)]
    pub lowest_confidence: Option<f32>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CodeintelBlastRadius {
    pub seeds: Vec<String>,
    pub unmatched_targets: Vec<String>,
    pub layers: CodeintelResponse<CodeintelBlastLayer>,
    pub total_impacted: u32,
}

/// `codeintel::CodeintelLayeredImpact`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CodeintelLayeredImpact {
    pub available: bool,
    #[serde(default)]
    pub reason: Option<String>,
    pub edges: CodeintelResponse<CodeintelEdge>,
    pub blast_radius: CodeintelBlastRadius,
}

/// `codeintel::CodeintelSymbolHit`, without the source text.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CodeintelSymbolHit {
    pub symbol_name: String,
    pub file_path: String,
    pub kind: String,
    pub span_start_line: u32,
    pub span_end_line: u32,
    pub score: f32,
}
