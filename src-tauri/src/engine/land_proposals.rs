//! Conflict proposal persistence in the Git object database (`refs/gitpulse/proposals/`),
//! conflict-file verdict caching (`ConflictFileKey`), bounded TTL/cap sweeping (`ProposalSweeper`),
//! and the tree-OID verification safety gate (`decide_land`).
//!
//! # Security & Durability Invariants
//!
//! - **Namespace**: Proposals live strictly under
//!   `refs/gitpulse/proposals/<sha256(branch)[:16]>/<source_commit_oid>`, outside
//!   `refs/heads/` and `refs/tags/`.
//! - **Quarantine isolation**: Every proposal commit is constructed inside a
//!   dedicated [`ObjectQuarantine`] (never a failed land's discarded quarantine)
//!   with ONLY the proposed file blobs at their repo paths, 2 parents
//!   `[tip, source_commit_oid]`, and server `now` timestamps (inherited
//!   `GIT_AUTHOR_DATE`/`GIT_COMMITTER_DATE` are stripped by `git_cli`).
//! - **Trailer injection safety**: `Resolver:` and `Requested-By:` trailer values
//!   are validated as printable single-line UTF-8 (rejecting `\n`, `\r`, `\t`,
//!   NUL, C0/C1 controls, `U+0085`, `U+2028`, `U+2029`); proposal commits
//!   ASCII-escape invalid values while resolution commits hard-reject them.
//! - **CAS safety**: Ref writes and sweeper/drop deletions always pass exact
//!   expected old OIDs (`update-ref --no-deref`), leaving concurrent newer
//!   overwrites intact and ignoring already-absent refs on post-land drop.
//! - **Auto-land safety gate (`decide_land`)**: Model-originated resolutions
//!   NEVER auto-land without exact `verified_tree_oid == candidate_tree_oid`;
//!   held resolutions (e.g. dual-model disagreement) NEVER auto-land even when
//!   verified.

use crate::engine::git_cli::{
    git_captured, git_captured_with_stdin, git_spawn_quarantined_streaming, git_text,
    read_batch_answers, read_objects_batch, resolve_git_common_dir, without_lazy_fetch,
    BatchObject,
};
use crate::engine::git_writer::{
    absent_oid_for_len, is_full_oid, validate_ref_name, SNAPSHOT_IDENTITY_ARGS,
};
use crate::engine::object_quarantine::ObjectQuarantine;
use crate::engine::process::{ProcessObserver, DEFAULT_TIMEOUT, MAX_OUTPUT_BYTES};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsStr;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Reserved ref prefix under which conflict proposals are persisted.
pub const PROPOSAL_REF_PREFIX: &str = "refs/gitpulse/proposals/";
/// Default proposal retention window: 7 days (168 hours).
pub const PROPOSAL_TTL_SECS: u64 = 7 * 24 * 3600;
/// Maximum retained proposals per target branch (newest kept).
pub const PROPOSAL_MAX_PER_BRANCH: usize = 20;
/// Default wall-clock budget for a coalesced proposal sweep.
pub const PROPOSAL_SWEEP_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum size of a single proposed file blob (16 MiB).
pub const MAX_PROPOSAL_FILE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum files permitted in a single proposal package.
pub const MAX_PROPOSAL_FILES: usize = 512;

const BRANCH_HASH_HEX_LEN: usize = 16;
const MAX_TRAILER_BYTES: usize = 1024;
const MAX_STDERR_BYTES: usize = 64 * 1024;
/// Byte budget per `cat-file --batch` chunk (48 MiB, safely below 64 MiB `MAX_OUTPUT_BYTES`).
const PROPOSAL_BATCH_BYTE_BUDGET: usize = 48 * 1024 * 1024;
/// Per-object framing overhead (`<oid> <type> <size>\n` + trailing `\n`) budgeted in each chunk.
const BATCH_OBJECT_HEADER_OVERHEAD: usize = 128;
/// Maximum pathspecs per `ls-tree` invocation to stay safely under OS argv limits.
const LS_TREE_PATHSPEC_CHUNK: usize = 256;
/// Maximum commit OIDs per `cat-file --batch` call in `list_proposals_report`.
const PROPOSAL_COMMIT_BATCH_COUNT: usize = 4096;

// ── Ref Naming & Validation ──────────────────────────────────────────────────

/// Computes the 16-char lowercase hex SHA-256 prefix for a branch name.
/// Strips an optional `refs/heads/` prefix so `"main"` and `"refs/heads/main"`
/// hash to the same namespace.
pub fn branch_proposal_hash(branch: &str) -> Result<String, CommandError> {
    let normalized = normalize_branch_name(branch)?;
    let digest = Sha256::digest(normalized.as_bytes());
    let mut hex = String::with_capacity(BRANCH_HASH_HEX_LEN);
    for byte in &digest[..BRANCH_HASH_HEX_LEN / 2] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Ok(hex)
}

fn normalize_branch_name(branch: &str) -> Result<&str, CommandError> {
    let trimmed = branch.strip_prefix("refs/heads/").unwrap_or(branch);
    if trimmed.is_empty()
        || trimmed == "HEAD"
        || trimmed.starts_with('-')
        || trimmed.contains('\0')
        || trimmed.chars().any(char::is_control)
    {
        return Err(format!("Invalid branch name for proposal ref: {branch:?}").into());
    }
    validate_ref_name(&format!("refs/heads/{trimmed}"))?;
    Ok(trimmed)
}

/// True iff `oid` is a full 40-char (SHA-1) or 64-char (SHA-256) lowercase hex OID.
pub fn is_full_lowercase_oid(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Constructs and validates `refs/gitpulse/proposals/<sha256(branch)[:16]>/<source_commit_oid>`.
pub fn proposal_ref_name(branch: &str, source_commit_oid: &str) -> Result<String, CommandError> {
    if !is_full_lowercase_oid(source_commit_oid) {
        return Err(format!(
            "Proposal source commit OID must be full lowercase hex, got {source_commit_oid:?}"
        )
        .into());
    }
    let hash16 = branch_proposal_hash(branch)?;
    let ref_name = format!("{PROPOSAL_REF_PREFIX}{hash16}/{source_commit_oid}");
    validate_proposal_ref(&ref_name)?;
    Ok(ref_name)
}

/// Validates that `ref_name` strictly matches
/// `refs/gitpulse/proposals/<16-hex>/<40-or-64-hex>` and passes Git ref rules.
pub fn validate_proposal_ref(ref_name: &str) -> Result<(), CommandError> {
    validate_ref_name(ref_name)?;
    if !is_valid_proposal_ref(ref_name) {
        return Err(format!(
            "Invalid proposal ref {ref_name:?}: expected {PROPOSAL_REF_PREFIX}<16-hex>/<oid>"
        )
        .into());
    }
    Ok(())
}

/// Strict predicate for `refs/gitpulse/proposals/<16-lowercase-hex>/<40|64-lowercase-hex>`.
pub fn is_valid_proposal_ref(ref_name: &str) -> bool {
    let Some(rest) = ref_name.strip_prefix(PROPOSAL_REF_PREFIX) else {
        return false;
    };
    let Some((hash16, oid)) = rest.split_once('/') else {
        return false;
    };
    if oid.contains('/') {
        return false;
    }
    hash16.len() == BRANCH_HASH_HEX_LEN
        && hash16
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        && is_full_lowercase_oid(oid)
}

// ── Trailer Validation & Escaping ────────────────────────────────────────────

fn is_forbidden_trailer_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\n' | '\r' | '\t' | '\0' | '\u{0085}' | '\u{2028}' | '\u{2029}'
        )
}

/// Validates a trailer value as non-empty printable single-line UTF-8.
/// Rejects `\n`, `\r`, `\t`, NUL, all C0/C1 control characters, `U+0085`,
/// `U+2028`, and `U+2029`.
pub fn validate_trailer_value(value: &str) -> Result<&str, CommandError> {
    if value.trim().is_empty() {
        return Err("Trailer value must not be empty".into());
    }
    if value.len() > MAX_TRAILER_BYTES {
        return Err(format!("Trailer value exceeds {MAX_TRAILER_BYTES} bytes").into());
    }
    if value.chars().any(is_forbidden_trailer_char) {
        return Err("Trailer value contains forbidden control or line-separator characters".into());
    }
    Ok(value)
}

/// Formats a trailer value for a proposal commit: valid printable single-line
/// values are kept verbatim; invalid values are escaped as printable single-line
/// quoted ASCII (analogous to Go's `strconv.QuoteToASCII`).
pub fn sanitize_proposal_trailer_value(value: &str) -> Result<String, CommandError> {
    if value.trim().is_empty() {
        return Err("Trailer value must not be empty".into());
    }
    if value.len() > MAX_TRAILER_BYTES * 4 {
        return Err("Trailer value exceeds maximum length".into());
    }
    if validate_trailer_value(value).is_ok() {
        return Ok(value.to_string());
    }
    let escaped: String = value.chars().flat_map(char::escape_default).collect();
    let bounded: String = escaped.chars().take(MAX_TRAILER_BYTES).collect();
    Ok(format!("\"{bounded}\""))
}

// ── ConflictFileKey & Verdict Cache ──────────────────────────────────────────

/// Content-addressed key for one conflicted file's 3-way merge inputs.
///
/// Deliberately excludes `tip` commit OID, `merge_base` commit OID, and commit
/// messages so cached resolutions survive unrelated commits landing on `main`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ConflictFileKey {
    pub path: String,
    pub base_oid: String,
    pub ours_oid: String,
    pub theirs_oid: String,
    pub base_mode: String,
    pub ours_mode: String,
    pub theirs_mode: String,
}

impl ConflictFileKey {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        path: impl Into<String>,
        base_oid: impl Into<String>,
        ours_oid: impl Into<String>,
        theirs_oid: impl Into<String>,
        base_mode: impl Into<String>,
        ours_mode: impl Into<String>,
        theirs_mode: impl Into<String>,
    ) -> Self {
        Self {
            path: path.into(),
            base_oid: base_oid.into(),
            ours_oid: ours_oid.into(),
            theirs_oid: theirs_oid.into(),
            base_mode: base_mode.into(),
            ours_mode: ours_mode.into(),
            theirs_mode: theirs_mode.into(),
        }
    }
}

/// Stage entry parsed from `git merge-tree --write-tree --no-messages -z`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MergeStageEntry {
    pub stage: u8,
    pub mode: String,
    pub oid: String,
}

/// Extracted conflict-file metadata from a quarantined `merge-tree --write-tree`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExtractedConflictFile {
    pub key: ConflictFileKey,
    pub stages: Vec<MergeStageEntry>,
    pub conflict_blob_bytes: Option<Vec<u8>>,
    pub conflict_blob_mode: Option<String>,
}

/// Quarantined 3-way merge inspection output (zero main-ODB or working-tree mutations).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct QuarantinedMergeInspection {
    pub clean: bool,
    pub merged_tree_oid: String,
    pub conflicts: Vec<ExtractedConflictFile>,
}

/// Origin of a conflict resolution verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ResolutionOrigin {
    /// Deterministic fast-rule / explicit human resolution.
    Rule,
    /// Model-originated resolution (must always pass exact tree-OID verification).
    Model,
}

/// Outcome of resolving a single conflicted file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FileResolutionOutcome {
    Resolved,
    Proposed,
    Unresolved,
}

/// Per-file resolution verdict stored in [`ConflictVerdictCache`] or [`LandAnswer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileResolutionVerdict {
    pub key: ConflictFileKey,
    pub(crate) outcome: FileResolutionOutcome,
    pub(crate) origin: ResolutionOrigin,
    /// Non-empty when resolution is held (e.g. dual-model disagreement).
    pub hold_reason: Option<String>,
    /// Optional resolved blob mode and bytes cached for reuse.
    pub resolved_mode: Option<String>,
    pub resolved_bytes: Option<Vec<u8>>,
}

impl FileResolutionVerdict {
    pub fn resolved_by_rule(
        key: ConflictFileKey,
        resolved_mode: Option<String>,
        resolved_bytes: Option<Vec<u8>>,
    ) -> Self {
        Self {
            key,
            outcome: FileResolutionOutcome::Resolved,
            origin: ResolutionOrigin::Rule,
            hold_reason: None,
            resolved_mode,
            resolved_bytes,
        }
    }

    pub fn proposed_by_model(
        key: ConflictFileKey,
        resolved_mode: Option<String>,
        resolved_bytes: Option<Vec<u8>>,
    ) -> Self {
        Self {
            key,
            outcome: FileResolutionOutcome::Proposed,
            origin: ResolutionOrigin::Model,
            hold_reason: None,
            resolved_mode,
            resolved_bytes,
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn held(
        key: ConflictFileKey,
        origin: ResolutionOrigin,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            key,
            outcome: FileResolutionOutcome::Proposed,
            origin,
            hold_reason: Some(reason.into()),
            resolved_mode: None,
            resolved_bytes: None,
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn unresolved(key: ConflictFileKey, origin: ResolutionOrigin) -> Self {
        Self {
            key,
            outcome: FileResolutionOutcome::Unresolved,
            origin,
            hold_reason: None,
            resolved_mode: None,
            resolved_bytes: None,
        }
    }
}

/// Reusable conflict resolution and tree-OID verification cache across tip moves.
#[derive(Debug, Default, Clone)]
pub struct ConflictVerdictCache {
    verdicts: HashMap<ConflictFileKey, FileResolutionVerdict>,
    current_keys: HashSet<ConflictFileKey>,
    verified_trees: HashSet<String>,
}

impl ConflictVerdictCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a file verdict keyed by its [`ConflictFileKey`].
    pub fn insert_verdict(&mut self, verdict: FileResolutionVerdict) {
        self.verdicts.insert(verdict.key.clone(), verdict);
    }

    /// Updates the set of active conflict keys for the latest branch tip so
    /// stale verdicts for files modified on `main` are ignored while unchanged
    /// keys remain reusable.
    pub fn set_current(&mut self, keys: &[ConflictFileKey]) {
        self.current_keys.clear();
        self.current_keys.extend(keys.iter().cloned());
    }

    /// Returns the cached verdict iff `key` is active in `current_keys` (or when
    /// `set_current` was not restricted, wait: if `set_current` was called, only
    /// current keys are returned; callers always call `set_current` for the new tip).
    pub fn get_current(&self, key: &ConflictFileKey) -> Option<&FileResolutionVerdict> {
        if !self.current_keys.contains(key) {
            return None;
        }
        self.verdicts.get(key)
    }

    /// Looks up a cached verdict directly by `ConflictFileKey` regardless of `current_keys`.
    pub fn get(&self, key: &ConflictFileKey) -> Option<&FileResolutionVerdict> {
        self.verdicts.get(key)
    }

    /// Records that `tree_oid` (exact Git tree object ID, never a commit SHA)
    /// passed verification.
    pub fn mark_verified_tree(&mut self, tree_oid: &str) -> Result<(), CommandError> {
        if !is_full_lowercase_oid(tree_oid) {
            return Err(format!("Invalid tree OID for verification cache: {tree_oid:?}").into());
        }
        self.verified_trees.insert(tree_oid.to_string());
        Ok(())
    }

    pub fn is_tree_verified(&self, tree_oid: &str) -> bool {
        is_full_lowercase_oid(tree_oid) && self.verified_trees.contains(tree_oid)
    }
}

// ── decide_land Safety Gate ──────────────────────────────────────────────────

/// Full resolution answer evaluated by [`decide_land`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LandAnswer {
    pub files: Vec<FileResolutionVerdict>,
}

/// Inputs to the [`decide_land`] safety gate.
#[derive(Debug, Clone, Copy)]
pub struct LandDecisionInput<'a> {
    pub answer: Option<&'a LandAnswer>,
    pub candidate_tree_oid: &'a str,
    pub verified_tree_oid: Option<&'a str>,
    pub verify_required: bool,
}

/// Reason [`decide_land`] blocked auto-landing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LandBlockReason {
    MissingAnswer,
    HeldDisagreement { path: String, reason: String },
    UnverifiedTree,
    TreeMismatch { candidate: String, verified: String },
    InvalidCandidateTree,
    UnresolvedFile { path: String },
    ProposedWithoutProposalFlag { path: String },
}

/// Decision returned by [`decide_land`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LandDecision {
    pub allowed: bool,
    pub proposes: bool,
    pub(crate) reason: Option<LandBlockReason>,
}

impl LandDecision {
    pub fn reason_message(&self) -> Option<String> {
        self.reason.as_ref().map(|r| match r {
            LandBlockReason::MissingAnswer => "no conflict resolution answer provided".to_string(),
            LandBlockReason::HeldDisagreement { path, reason } => {
                format!("resolution held for {path}: {reason}")
            }
            LandBlockReason::UnverifiedTree => {
                "resolved tree has not passed verification".to_string()
            }
            LandBlockReason::TreeMismatch {
                candidate,
                verified,
            } => format!("verified tree {verified} does not match candidate tree {candidate}"),
            LandBlockReason::InvalidCandidateTree => {
                "candidate tree OID is missing or invalid".to_string()
            }
            LandBlockReason::UnresolvedFile { path } => {
                format!("conflict remains unresolved for {path}")
            }
            LandBlockReason::ProposedWithoutProposalFlag { path } => {
                format!("file {path} has proposed outcome without proposal gate")
            }
        })
    }
}

fn answer_has_holds(answer: &LandAnswer) -> Option<(&str, &str)> {
    answer.files.iter().find_map(|f| {
        f.hold_reason
            .as_deref()
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .map(|r| (f.key.path.as_str(), r))
    })
}

/// Fail-safe classification: ANY file not explicitly marked `ResolutionOrigin::Rule`
/// (or having `FileResolutionOutcome::Proposed`) counts as model-originated and
/// requires exact tree-OID verification.
fn answer_proposes(answer: &LandAnswer) -> bool {
    answer
        .files
        .iter()
        .any(|f| f.origin != ResolutionOrigin::Rule || f.outcome == FileResolutionOutcome::Proposed)
}

/// Safety gate governing whether a conflict resolution may auto-land:
///
/// 1. `answer == None` -> blocked.
/// 2. Any held file (non-empty `hold_reason`, e.g., dual-model disagreement) ->
///    ALWAYS blocked, even when `verified_tree_oid == Some(candidate_tree_oid)`.
/// 3. Fail-safe `proposes`: any file not explicitly `OriginRule` (or marked
///    `Proposed`) requires `verified_tree_oid == Some(candidate_tree_oid)`.
/// 4. When `proposes || verify_required`, exact tree-OID equality is mandatory.
/// 5. Every file must be `Resolved` or (only when `proposes`) `Proposed`.
pub fn decide_land(input: &LandDecisionInput<'_>) -> LandDecision {
    let Some(answer) = input.answer else {
        return LandDecision {
            allowed: false,
            proposes: false,
            reason: Some(LandBlockReason::MissingAnswer),
        };
    };

    if let Some((path, reason)) = answer_has_holds(answer) {
        return LandDecision {
            allowed: false,
            proposes: answer_proposes(answer),
            reason: Some(LandBlockReason::HeldDisagreement {
                path: path.to_string(),
                reason: reason.to_string(),
            }),
        };
    }

    let proposes = answer_proposes(answer);

    if proposes || input.verify_required {
        if !is_full_lowercase_oid(input.candidate_tree_oid) {
            return LandDecision {
                allowed: false,
                proposes,
                reason: Some(LandBlockReason::InvalidCandidateTree),
            };
        }
        let Some(verified) = input.verified_tree_oid.filter(|v| !v.is_empty()) else {
            return LandDecision {
                allowed: false,
                proposes,
                reason: Some(LandBlockReason::UnverifiedTree),
            };
        };
        if !is_full_lowercase_oid(verified) || verified != input.candidate_tree_oid {
            return LandDecision {
                allowed: false,
                proposes,
                reason: Some(LandBlockReason::TreeMismatch {
                    candidate: input.candidate_tree_oid.to_string(),
                    verified: verified.to_string(),
                }),
            };
        }
    }

    for file in &answer.files {
        match file.outcome {
            FileResolutionOutcome::Resolved => {}
            FileResolutionOutcome::Proposed if proposes => {}
            FileResolutionOutcome::Proposed => {
                return LandDecision {
                    allowed: false,
                    proposes,
                    reason: Some(LandBlockReason::ProposedWithoutProposalFlag {
                        path: file.key.path.clone(),
                    }),
                };
            }
            FileResolutionOutcome::Unresolved => {
                return LandDecision {
                    allowed: false,
                    proposes,
                    reason: Some(LandBlockReason::UnresolvedFile {
                        path: file.key.path.clone(),
                    }),
                };
            }
        }
    }

    LandDecision {
        allowed: true,
        proposes,
        reason: None,
    }
}

// ── Proposal Data Types ──────────────────────────────────────────────────────

/// A single proposed file to persist inside an ODB proposal commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposedFileInput {
    pub path: String,
    /// Git file mode: `"100644"`, `"100755"`, or `"120000"`.
    pub mode: String,
    pub bytes: Vec<u8>,
}

/// Request to create and persist an ODB conflict proposal ref.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateProposalRequest {
    pub branch: String,
    pub tip_oid: String,
    pub source_commit_oid: String,
    pub resolver: String,
    pub requested_by: String,
    pub files: Vec<ProposedFileInput>,
    /// Optional explicit CAS expected old OID. When `None`, reads the current
    /// exact ref (or all-zeros when absent) before atomic CAS update.
    pub expected_old_oid: Option<String>,
}

/// Summary metadata of one stored proposal ref.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

/// Result of listing proposals, including count of skipped non-commit/symbolic refs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalListReport {
    pub proposals: Vec<ProposalSummary>,
    pub skipped: usize,
}

/// Full hydrated ODB proposal package including proposed file contents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposalPackage {
    pub summary: ProposalSummary,
    pub files: Vec<ProposedFileEntry>,
}

/// One proposed file stored inside a proposal commit's sparse tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposedFileEntry {
    pub path: String,
    pub mode: String,
    pub blob_oid: String,
    pub bytes: Vec<u8>,
}

/// Result of one [`ProposalSweeper`] pass.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SweepReport {
    pub deleted_expired: usize,
    pub deleted_excess: usize,
    pub kept: usize,
    pub skipped: usize,
    pub cas_conflicts: usize,
    pub already_gone: usize,
}

impl SweepReport {
    /// Total proposal refs reclaimed (or eligible to reclaim in a dry-run preview).
    pub fn total_reclaimable(&self) -> usize {
        self.deleted_expired.saturating_add(self.deleted_excess)
    }
}

// ── Quarantined Git Plumbing Helpers ─────────────────────────────────────────

fn quarantine_alternates(repo: &Path) -> Result<std::ffi::OsString, CommandError> {
    let objects = resolve_git_common_dir(repo)?.join("objects");
    if !objects.is_absolute() || !objects.is_dir() {
        return Err(format!(
            "{} is not the repository's object directory",
            objects.display()
        )
        .into());
    }
    if cfg!(windows) && objects.to_string_lossy().contains(';') {
        return Err(format!(
            "alternates path {} holds the list separator ';'",
            objects.display()
        )
        .into());
    }
    std::env::join_paths([&objects])
        .map_err(|e| format!("Failed to construct alternates path: {e}").into())
}

fn read_bounded_stream<R: Read>(mut reader: R, cap: usize) -> Result<(Vec<u8>, bool), String> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => return Ok((buf, false)),
            Ok(n) => {
                if buf.len().saturating_add(n) > cap {
                    let take = cap.saturating_sub(buf.len());
                    buf.extend_from_slice(&chunk[..take]);
                    return Ok((buf, true));
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
}

fn run_quarantined_with_stdin(
    repo: &Path,
    quarantine: &ObjectQuarantine,
    alternates: &OsStr,
    args: &[&str],
    stdin_bytes: &[u8],
    timeout: Duration,
) -> Result<Vec<u8>, CommandError> {
    let mut child =
        git_spawn_quarantined_streaming(repo, args, quarantine.path(), alternates, timeout)?;
    let Some(mut stdin) = child.take_stdin() else {
        return Err("Quarantined git command missing stdin pipe".into());
    };
    let Some(stdout) = child.take_stdout() else {
        return Err("Quarantined git command missing stdout pipe".into());
    };
    let stderr = child.take_stderr();

    let (write_res, stdout_res, stderr_res) = std::thread::scope(|scope| {
        let writer = scope.spawn(move || -> Result<(), String> {
            let res = stdin.write_all(stdin_bytes).and_then(|()| stdin.flush());
            drop(stdin);
            res.map_err(|e| e.to_string())
        });
        let err_reader = scope.spawn(move || -> Vec<u8> {
            match stderr {
                Some(pipe) => read_bounded_stream(pipe, MAX_STDERR_BYTES)
                    .map(|(b, _)| b)
                    .unwrap_or_default(),
                None => Vec::new(),
            }
        });
        let out_res = read_bounded_stream(stdout, MAX_OUTPUT_BYTES);
        let write_res = writer
            .join()
            .unwrap_or_else(|_| Err("stdin writer panicked".to_string()));
        let err_bytes = err_reader.join().unwrap_or_default();
        (write_res, out_res, err_bytes)
    });

    let status = child
        .wait_and_reap()
        .map_err(|e| format!("Failed waiting for quarantined git command: {e}"))?;
    let (out_bytes, truncated) =
        stdout_res.map_err(|e| format!("Failed reading quarantined git stdout: {e}"))?;
    if truncated {
        return Err("Quarantined git output exceeded cap".into());
    }
    if !status.success() {
        let err_text = String::from_utf8_lossy(&stderr_res).trim().to_string();
        let write_note = write_res.err().unwrap_or_default();
        return Err(format!(
            "Quarantined git {:?} failed (exit {:?}): {} {}",
            args.first().copied().unwrap_or("git"),
            status.code(),
            err_text,
            write_note
        )
        .trim()
        .to_string()
        .into());
    }
    write_res.map_err(|e| format!("Failed writing stdin to quarantined git command: {e}"))?;
    Ok(out_bytes)
}

// ── Path & Tree Building ─────────────────────────────────────────────────────

fn validate_proposed_path(path: &str) -> Result<Vec<&str>, CommandError> {
    if path.is_empty() || path.contains('\0') || path.starts_with('/') || path.ends_with('/') {
        return Err(format!("Invalid proposed file path: {path:?}").into());
    }
    let mut segments = Vec::new();
    for component in Path::new(path).components() {
        match component {
            Component::Normal(name) => {
                if crate::engine::git_cli::is_git_metadata_component(name) {
                    return Err(format!("Git metadata path cannot be proposed: {path:?}").into());
                }
                let text = name
                    .to_str()
                    .ok_or_else(|| format!("Proposed path is not valid UTF-8: {path:?}"))?;
                if text.is_empty() || text == "." || text == ".." || text.contains('\\') {
                    return Err(format!("Invalid proposed path segment in {path:?}").into());
                }
                segments.push(text);
            }
            Component::CurDir
            | Component::ParentDir
            | Component::RootDir
            | Component::Prefix(_) => {
                return Err(format!("Proposed path must be normalized relative: {path:?}").into());
            }
        }
    }
    if segments.is_empty() {
        return Err(format!("Empty proposed path: {path:?}").into());
    }
    Ok(segments)
}

#[derive(Default)]
struct SparseTreeNode {
    files: BTreeMap<String, (String, String)>,
    dirs: BTreeMap<String, SparseTreeNode>,
}

impl SparseTreeNode {
    fn insert(
        &mut self,
        segments: &[&str],
        mode: String,
        blob_oid: String,
        full_path: &str,
    ) -> Result<(), CommandError> {
        let Some((head, tail)) = segments.split_first() else {
            return Err(format!("Empty path segments for {full_path:?}").into());
        };
        if tail.is_empty() {
            if self.dirs.contains_key(*head) || self.files.contains_key(*head) {
                return Err(format!(
                    "Duplicate or file/directory colliding proposed path: {full_path:?}"
                )
                .into());
            }
            self.files.insert((*head).to_string(), (mode, blob_oid));
            Ok(())
        } else {
            if self.files.contains_key(*head) {
                return Err(
                    format!("File/directory collision in proposed path: {full_path:?}").into(),
                );
            }
            let child = self.dirs.entry((*head).to_string()).or_default();
            child.insert(tail, mode, blob_oid, full_path)
        }
    }

    fn write_tree_quarantined(
        &self,
        repo: &Path,
        quarantine: &ObjectQuarantine,
        alternates: &OsStr,
        created_oids: &mut Vec<String>,
    ) -> Result<String, CommandError> {
        let mut mktree_input = Vec::new();
        for (name, (mode, blob_oid)) in &self.files {
            mktree_input.extend_from_slice(format!("{mode} blob {blob_oid}\t{name}\0").as_bytes());
        }
        for (name, subtree) in &self.dirs {
            let subtree_oid =
                subtree.write_tree_quarantined(repo, quarantine, alternates, created_oids)?;
            mktree_input
                .extend_from_slice(format!("040000 tree {subtree_oid}\t{name}\0").as_bytes());
        }
        let out = run_quarantined_with_stdin(
            repo,
            quarantine,
            alternates,
            &["mktree", "-z"],
            &mktree_input,
            DEFAULT_TIMEOUT,
        )?;
        let tree_oid = String::from_utf8_lossy(&out).trim().to_string();
        if !is_full_lowercase_oid(&tree_oid) {
            return Err(format!("mktree returned invalid tree OID: {tree_oid:?}").into());
        }
        created_oids.push(tree_oid.clone());
        Ok(tree_oid)
    }
}

fn verify_commit_oid(repo: &Path, oid: &str, label: &str) -> Result<(), CommandError> {
    if !is_full_lowercase_oid(oid) {
        return Err(format!("{label} must be a full lowercase commit OID, got {oid:?}").into());
    }
    let spec = format!("{oid}^{{commit}}");
    let resolved = git_text(repo, &["rev-parse", "--verify", "--end-of-options", &spec])?;
    if resolved.trim() != oid {
        return Err(format!(
            "{label} {oid} did not resolve to itself (got {:?})",
            resolved.trim()
        )
        .into());
    }
    Ok(())
}

/// Reads an exact ref target without Git DWIM fallback. Returns `None` if absent.
/// Rejects symbolic refs and non-commit targets.
fn read_exact_proposal_ref(
    repo: &Path,
    ref_name: &str,
) -> Result<Option<(String, i64)>, CommandError> {
    validate_proposal_ref(ref_name)?;
    let raw = git_text(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname)%00%(objectname)%00%(objecttype)%00%(symref)%00%(committerdate:unix)",
            ref_name,
        ],
    )?;
    for line in raw.lines() {
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split('\0');
        let found_ref = parts.next().unwrap_or_default();
        if found_ref != ref_name {
            continue;
        }
        let oid = parts.next().unwrap_or_default().trim();
        let obj_type = parts.next().unwrap_or_default().trim();
        let symref = parts.next().unwrap_or_default().trim();
        let committer_unix_str = parts.next().unwrap_or_default().trim();
        if !symref.is_empty() {
            return Err(format!("Refusing symbolic proposal ref {ref_name} -> {symref}").into());
        }
        if obj_type != "commit" {
            return Err(format!(
                "Proposal ref {ref_name} targets non-commit object type {obj_type:?}"
            )
            .into());
        }
        if !is_full_lowercase_oid(oid) {
            return Err(format!("Proposal ref {ref_name} holds invalid OID {oid:?}").into());
        }
        let committer_unix = committer_unix_str
            .parse::<i64>()
            .map_err(|_| format!("Invalid committer timestamp on {ref_name}"))?;
        return Ok(Some((oid.to_string(), committer_unix)));
    }
    Ok(None)
}

// ── Create / Read / List / Drop Proposals ────────────────────────────────────

/// Builds a proposal commit in a **separate [`ObjectQuarantine`]** holding ONLY
/// the proposed file blobs at their repo paths, 2 parents `[tip_oid, source_commit_oid]`,
/// server `now` timestamps, and validated/escaped single-line trailers (`Resolver:`,
/// `Requested-By:`), migrates the objects to the repository's ODB, and writes
/// `refs/gitpulse/proposals/<sha256(branch)[:16]>/<source_commit_oid>` atomically
/// via CAS (`update-ref --no-deref`).
pub fn create_proposal(
    repo: &Path,
    request: &CreateProposalRequest,
) -> Result<ProposalSummary, CommandError> {
    if request.files.is_empty() {
        return Err("Proposal must contain at least one proposed file".into());
    }
    if request.files.len() > MAX_PROPOSAL_FILES {
        return Err(format!("Proposal exceeds maximum file count ({MAX_PROPOSAL_FILES})").into());
    }
    verify_commit_oid(repo, &request.tip_oid, "tip_oid")?;
    verify_commit_oid(repo, &request.source_commit_oid, "source_commit_oid")?;

    let ref_name = proposal_ref_name(&request.branch, &request.source_commit_oid)?;
    let branch_hash = branch_proposal_hash(&request.branch)?;
    let resolver = sanitize_proposal_trailer_value(&request.resolver)?;
    let requested_by = sanitize_proposal_trailer_value(&request.requested_by)?;

    let mut parsed_files = Vec::with_capacity(request.files.len());
    for file in &request.files {
        if !matches!(file.mode.as_str(), "100644" | "100755" | "120000") {
            return Err(format!(
                "Unsupported Git mode {:?} for proposed file {:?}",
                file.mode, file.path
            )
            .into());
        }
        if file.bytes.len() > MAX_PROPOSAL_FILE_BYTES {
            return Err(format!(
                "Proposed file {:?} exceeds {MAX_PROPOSAL_FILE_BYTES} bytes",
                file.path
            )
            .into());
        }
        let segments = validate_proposed_path(&file.path)?;
        parsed_files.push((file, segments));
    }

    // Read observed current ref before quarantine/migration if caller did not supply CAS expected_old.
    let expected_old = match &request.expected_old_oid {
        Some(expected) => {
            if !is_full_lowercase_oid(expected)
                && expected != absent_oid_for_len(request.source_commit_oid.len())
            {
                return Err(format!("Invalid expected_old_oid: {expected:?}").into());
            }
            expected.clone()
        }
        None => match read_exact_proposal_ref(repo, &ref_name)? {
            Some((oid, _)) => oid,
            None => absent_oid_for_len(request.source_commit_oid.len()).to_string(),
        },
    };

    // Build all proposal objects inside a dedicated ObjectQuarantine.
    let quarantine = ObjectQuarantine::new(repo).map_err(|e| CommandError::plain(e.to_string()))?;
    let alternates = quarantine_alternates(repo)?;
    let mut created_oids: Vec<String> = Vec::new();
    let mut root_node = SparseTreeNode::default();

    for (file, segments) in &parsed_files {
        let blob_out = run_quarantined_with_stdin(
            repo,
            &quarantine,
            &alternates,
            &["hash-object", "-w", "--no-filters", "--stdin"],
            &file.bytes,
            DEFAULT_TIMEOUT,
        )?;
        let blob_oid = String::from_utf8_lossy(&blob_out).trim().to_string();
        if !is_full_lowercase_oid(&blob_oid) {
            return Err(format!("hash-object returned invalid OID: {blob_oid:?}").into());
        }
        created_oids.push(blob_oid.clone());
        root_node.insert(segments, file.mode.clone(), blob_oid, &file.path)?;
    }

    let tree_oid =
        root_node.write_tree_quarantined(repo, &quarantine, &alternates, &mut created_oids)?;

    let message = format!(
        "gitpulse: proposals for landing {} onto {}\n\nResolver: {resolver}\nRequested-By: {requested_by}\n",
        request.source_commit_oid, request.tip_oid
    );

    let mut commit_args: Vec<&str> = SNAPSHOT_IDENTITY_ARGS.to_vec();
    commit_args.extend(["commit-tree", &tree_oid, "-p", &request.tip_oid]);
    if request.source_commit_oid != request.tip_oid {
        commit_args.extend(["-p", &request.source_commit_oid]);
    }
    commit_args.extend(["-F", "-"]);

    // `git_spawn_quarantined_streaming` strips GIT_AUTHOR_DATE and
    // GIT_COMMITTER_DATE via `pin_git_environment`, so Git records server `now`.
    let commit_out = run_quarantined_with_stdin(
        repo,
        &quarantine,
        &alternates,
        &commit_args,
        message.as_bytes(),
        DEFAULT_TIMEOUT,
    )?;
    let proposal_commit_oid = String::from_utf8_lossy(&commit_out).trim().to_string();
    if !is_full_lowercase_oid(&proposal_commit_oid) {
        return Err(format!("commit-tree returned invalid OID: {proposal_commit_oid:?}").into());
    }
    created_oids.push(proposal_commit_oid.clone());

    // Migrate objects from quarantine into the repository ODB before CAS update-ref.
    let mut oid_list = String::new();
    for oid in &created_oids {
        oid_list.push_str(oid);
        oid_list.push('\n');
    }
    let pack_bytes = run_quarantined_with_stdin(
        repo,
        &quarantine,
        &alternates,
        &["pack-objects", "--stdout", "-q"],
        oid_list.as_bytes(),
        DEFAULT_TIMEOUT,
    )?;
    let unpack_run = git_captured_with_stdin(repo, &["unpack-objects", "-q"], &pack_bytes)?
        .require_complete("git unpack-objects")?;
    if !unpack_run.success {
        return Err(format!(
            "Failed to migrate proposal objects from quarantine: {}",
            String::from_utf8_lossy(&unpack_run.stderr).trim()
        )
        .into());
    }
    drop(quarantine);

    // Atomic CAS ref update.
    let update_run = git_captured(
        repo,
        &[
            "update-ref",
            "--no-deref",
            &ref_name,
            &proposal_commit_oid,
            &expected_old,
        ],
    )?
    .require_complete("git update-ref")?;
    if !update_run.success {
        return Err(format!(
            "CAS ref update failed for {ref_name} (expected {expected_old}): {}",
            String::from_utf8_lossy(&update_run.stderr).trim()
        )
        .into());
    }

    let (_, committer_unix) = read_exact_proposal_ref(repo, &ref_name)?
        .ok_or_else(|| format!("Proposal ref {ref_name} missing immediately after write"))?;

    Ok(ProposalSummary {
        ref_name,
        branch_hash,
        source_commit_oid: request.source_commit_oid.clone(),
        proposal_commit_oid,
        tree_oid,
        tip_oid: request.tip_oid.clone(),
        committer_unix,
        resolver,
        requested_by,
    })
}

fn parse_proposal_commit_bytes(
    ref_name: &str,
    proposal_commit_oid: &str,
    committer_unix: i64,
    raw_bytes: &[u8],
) -> Result<ProposalSummary, CommandError> {
    let raw = String::from_utf8_lossy(raw_bytes);
    let (header, body) = raw
        .split_once("\n\n")
        .ok_or_else(|| format!("Proposal commit {proposal_commit_oid} has no message body"))?;

    let mut tree_oid: Option<String> = None;
    let mut parents: Vec<String> = Vec::new();
    for line in header.lines() {
        if let Some(rest) = line.strip_prefix("tree ") {
            tree_oid = Some(rest.trim().to_string());
        } else if let Some(rest) = line.strip_prefix("parent ") {
            parents.push(rest.trim().to_string());
        }
    }
    let tree_oid = tree_oid
        .filter(|oid| is_full_lowercase_oid(oid))
        .ok_or_else(|| format!("Proposal commit {proposal_commit_oid} missing valid tree"))?;
    let tip_oid = parents
        .first()
        .filter(|oid| is_full_lowercase_oid(oid))
        .cloned()
        .ok_or_else(|| format!("Proposal commit {proposal_commit_oid} missing tip parent"))?;

    let rest = ref_name
        .strip_prefix(PROPOSAL_REF_PREFIX)
        .ok_or_else(|| format!("Invalid proposal ref {ref_name:?}"))?;
    let (branch_hash, source_commit_oid_from_ref) = rest
        .split_once('/')
        .ok_or_else(|| format!("Invalid proposal ref {ref_name:?}"))?;

    let source_commit_oid = parents
        .get(1)
        .filter(|oid| is_full_lowercase_oid(oid))
        .cloned()
        .unwrap_or_else(|| source_commit_oid_from_ref.to_string());

    let mut resolver = String::new();
    let mut requested_by = String::new();
    for line in body.lines() {
        if let Some(val) = line.strip_prefix("Resolver: ") {
            if resolver.is_empty() {
                resolver = val.trim().to_string();
            }
        } else if let Some(val) = line.strip_prefix("Requested-By: ") {
            if requested_by.is_empty() {
                requested_by = val.trim().to_string();
            }
        }
    }

    Ok(ProposalSummary {
        ref_name: ref_name.to_string(),
        branch_hash: branch_hash.to_string(),
        source_commit_oid,
        proposal_commit_oid: proposal_commit_oid.to_string(),
        tree_oid,
        tip_oid,
        committer_unix,
        resolver,
        requested_by,
    })
}

fn parse_proposal_commit(
    repo: &Path,
    ref_name: &str,
    proposal_commit_oid: &str,
    committer_unix: i64,
) -> Result<ProposalSummary, CommandError> {
    let raw = git_text(repo, &["cat-file", "commit", proposal_commit_oid])?;
    parse_proposal_commit_bytes(
        ref_name,
        proposal_commit_oid,
        committer_unix,
        raw.as_bytes(),
    )
}

/// Packs unique `(oid, byte_size)` items into chunks whose combined payload
/// (including `cat-file --batch` framing overhead) stays within `budget` bytes.
fn chunk_oids_by_size(items: &[(String, usize)], budget: usize) -> Vec<Vec<String>> {
    let mut seen: HashSet<&str> = HashSet::with_capacity(items.len());
    let mut chunks: Vec<Vec<String>> = Vec::new();
    let mut current: Vec<String> = Vec::new();
    let mut current_bytes: usize = 0;

    for (oid, size) in items {
        if !seen.insert(oid.as_str()) {
            continue;
        }
        let cost = size.saturating_add(BATCH_OBJECT_HEADER_OVERHEAD);
        if !current.is_empty() && current_bytes.saturating_add(cost) > budget {
            chunks.push(std::mem::take(&mut current));
            current_bytes = 0;
        }
        current.push(oid.clone());
        current_bytes = current_bytes.saturating_add(cost);
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

/// Reads a proposal package by `(branch, source_commit_oid)`.
/// Returns `Ok(None)` when the proposal ref does not exist.
pub fn read_proposal(
    repo: &Path,
    branch: &str,
    source_commit_oid: &str,
) -> Result<Option<ProposalPackage>, CommandError> {
    let ref_name = proposal_ref_name(branch, source_commit_oid)?;
    read_proposal_by_ref(repo, &ref_name)
}

/// Reads a proposal package by exact full proposal ref (`refs/gitpulse/proposals/<hash16>/<oid>`).
pub fn read_proposal_by_ref(
    repo: &Path,
    ref_name: &str,
) -> Result<Option<ProposalPackage>, CommandError> {
    let Some((proposal_commit_oid, committer_unix)) = read_exact_proposal_ref(repo, ref_name)?
    else {
        return Ok(None);
    };
    let summary = parse_proposal_commit(repo, ref_name, &proposal_commit_oid, committer_unix)?;

    let ls_run = git_captured(repo, &["ls-tree", "-r", "-l", "-z", &summary.tree_oid])?
        .require_complete("git ls-tree")?;
    if !ls_run.success {
        return Err(format!(
            "Failed reading proposal tree {}: {}",
            summary.tree_oid,
            String::from_utf8_lossy(&ls_run.stderr).trim()
        )
        .into());
    }

    struct ProposalTreeEntry {
        path: String,
        mode: String,
        blob_oid: String,
        size: usize,
    }

    let mut entries: Vec<ProposalTreeEntry> = Vec::new();
    for record in ls_run.stdout.split(|&b| b == 0).filter(|r| !r.is_empty()) {
        if entries.len() >= MAX_PROPOSAL_FILES {
            return Err(format!(
                "Proposal tree {} exceeds maximum file count ({MAX_PROPOSAL_FILES})",
                summary.tree_oid
            )
            .into());
        }
        let Some(tab) = record.iter().position(|&b| b == b'\t') else {
            return Err("Malformed ls-tree record in proposal tree".into());
        };
        let meta = std::str::from_utf8(&record[..tab])
            .map_err(|e| format!("Invalid UTF-8 in proposal ls-tree header: {e}"))?;
        let path = std::str::from_utf8(&record[tab + 1..])
            .map_err(|e| format!("Invalid UTF-8 in proposal file path: {e}"))?;
        let mut fields = meta.split_whitespace();
        let mode = fields.next().unwrap_or_default();
        let obj_type = fields.next().unwrap_or_default();
        let blob_oid = fields.next().unwrap_or_default();
        let size_text = fields.next().unwrap_or_default();
        if obj_type != "blob" || !is_full_lowercase_oid(blob_oid) {
            return Err(format!(
                "Invalid proposal tree entry for {path:?}: type={obj_type:?}, oid={blob_oid:?}"
            )
            .into());
        }
        validate_proposed_path(path)?;
        let size: usize = size_text
            .parse()
            .map_err(|_| format!("Invalid blob size for {blob_oid}"))?;
        if size > MAX_PROPOSAL_FILE_BYTES {
            return Err(format!(
                "Proposal blob {blob_oid} ({path}) exceeds {MAX_PROPOSAL_FILE_BYTES} bytes"
            )
            .into());
        }
        entries.push(ProposalTreeEntry {
            path: path.to_string(),
            mode: mode.to_string(),
            blob_oid: blob_oid.to_string(),
            size,
        });
    }

    let oid_sizes: Vec<(String, usize)> = entries
        .iter()
        .map(|entry| (entry.blob_oid.clone(), entry.size))
        .collect();
    let chunks = chunk_oids_by_size(&oid_sizes, PROPOSAL_BATCH_BYTE_BUDGET);

    let mut blobs: HashMap<String, Vec<u8>> = HashMap::with_capacity(entries.len());
    for chunk in chunks {
        let answers = read_objects_batch(
            repo,
            &chunk,
            BatchObject {
                kind: "blob",
                noun: "proposal blob",
            },
            MAX_OUTPUT_BYTES,
            &|bytes| bytes.to_vec(),
        );
        for oid in chunk {
            let bytes = answers
                .get(&oid)
                .ok_or_else(|| format!("Missing batch answer for proposal blob {oid}"))?
                .clone()?;
            blobs.insert(oid, bytes);
        }
    }

    let mut files = Vec::with_capacity(entries.len());
    for entry in entries {
        let bytes = blobs
            .get(&entry.blob_oid)
            .ok_or_else(|| format!("Missing proposal blob {}", entry.blob_oid))?
            .clone();
        files.push(ProposedFileEntry {
            path: entry.path,
            mode: entry.mode,
            blob_oid: entry.blob_oid,
            bytes,
        });
    }

    Ok(Some(ProposalPackage { summary, files }))
}

/// Lists proposals under `refs/gitpulse/proposals/` (or for a single `branch`
/// when `Some`), sorted newest first. Skips symbolic refs or non-commit targets
/// cleanly and counts them in `skipped`.
pub fn list_proposals_report(
    repo: &Path,
    branch: Option<&str>,
) -> Result<ProposalListReport, CommandError> {
    let prefix = match branch {
        Some(b) => format!("{PROPOSAL_REF_PREFIX}{}/", branch_proposal_hash(b)?),
        None => PROPOSAL_REF_PREFIX.to_string(),
    };
    let raw = git_text(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname)%00%(objectname)%00%(objecttype)%00%(symref)%00%(committerdate:unix)",
            &prefix,
        ],
    )?;

    let mut candidates: Vec<(&str, &str, i64)> = Vec::new();
    let mut skipped = 0usize;
    for line in raw.lines() {
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split('\0');
        let ref_name = parts.next().unwrap_or_default();
        let oid = parts.next().unwrap_or_default().trim();
        let obj_type = parts.next().unwrap_or_default().trim();
        let symref = parts.next().unwrap_or_default().trim();
        let committer_unix_str = parts.next().unwrap_or_default().trim();

        if !symref.is_empty()
            || obj_type != "commit"
            || !is_valid_proposal_ref(ref_name)
            || !is_full_lowercase_oid(oid)
        {
            skipped += 1;
            continue;
        }
        let Ok(committer_unix) = committer_unix_str.parse::<i64>() else {
            skipped += 1;
            continue;
        };
        candidates.push((ref_name, oid, committer_unix));
    }

    let mut unique_oids: Vec<String> = Vec::with_capacity(candidates.len());
    let mut seen_oids: HashSet<&str> = HashSet::with_capacity(candidates.len());
    for &(_, oid, _) in &candidates {
        if seen_oids.insert(oid) {
            unique_oids.push(oid.to_string());
        }
    }

    let mut commit_bytes: HashMap<String, Vec<u8>> = HashMap::with_capacity(unique_oids.len());
    for chunk in unique_oids.chunks(PROPOSAL_COMMIT_BATCH_COUNT) {
        let mut remaining: Vec<String> = chunk.to_vec();
        while !remaining.is_empty() {
            let answers = read_objects_batch(
                repo,
                &remaining,
                BatchObject {
                    kind: "commit",
                    noun: "proposal commit",
                },
                MAX_OUTPUT_BYTES,
                &|bytes| bytes.to_vec(),
            );
            let mut next_remaining: Vec<String> = Vec::new();
            let mut progressed = false;
            for oid in remaining {
                match answers.get(&oid) {
                    Some(Ok(bytes)) => {
                        commit_bytes.insert(oid, bytes.clone());
                        progressed = true;
                    }
                    Some(Err(err))
                        if err
                            .message()
                            .contains("before this proposal commit was read")
                            || err.message().contains("inside the proposal commit") =>
                    {
                        next_remaining.push(oid);
                    }
                    _ => {
                        progressed = true;
                    }
                }
            }
            if !progressed {
                break;
            }
            remaining = next_remaining;
        }
    }

    let mut proposals = Vec::with_capacity(candidates.len());
    for (ref_name, oid, committer_unix) in candidates {
        let Some(raw_commit) = commit_bytes.get(oid) else {
            skipped += 1;
            continue;
        };
        match parse_proposal_commit_bytes(ref_name, oid, committer_unix, raw_commit) {
            Ok(summary) => proposals.push(summary),
            Err(_) => skipped += 1,
        }
    }

    proposals.sort_by(|a, b| {
        b.committer_unix
            .cmp(&a.committer_unix)
            .then_with(|| a.ref_name.cmp(&b.ref_name))
    });
    Ok(ProposalListReport { proposals, skipped })
}

/// Lists proposals under `refs/gitpulse/proposals/` (or for `branch`), newest first.
pub fn list_proposals(
    repo: &Path,
    branch: Option<&str>,
) -> Result<Vec<ProposalSummary>, CommandError> {
    Ok(list_proposals_report(repo, branch)?.proposals)
}

/// Idempotently drops a proposal ref on successful land via CAS (`OldOID = observed,
/// NewOID = ZeroOID`). Returns `Ok(true)` if deleted, `Ok(false)` if already absent
/// (or concurrently deleted by a sweep). Refuses symbolic/non-commit refs or a
/// concurrent overwrite to a different OID.
pub fn drop_proposal(
    repo: &Path,
    branch: &str,
    source_commit_oid: &str,
) -> Result<bool, CommandError> {
    let ref_name = proposal_ref_name(branch, source_commit_oid)?;
    drop_proposal_by_ref(repo, &ref_name)
}

/// Idempotent CAS drop of an exact proposal ref (`refs/gitpulse/proposals/<hash16>/<oid>`).
pub fn drop_proposal_by_ref(repo: &Path, ref_name: &str) -> Result<bool, CommandError> {
    let Some((observed_oid, _)) = read_exact_proposal_ref(repo, ref_name)? else {
        return Ok(false);
    };
    let run = git_captured(
        repo,
        &["update-ref", "-d", "--no-deref", ref_name, &observed_oid],
    )?
    .require_complete("git update-ref -d")?;
    if run.success {
        return Ok(true);
    }
    // Idempotent if a concurrent sweeper deleted it before our delete landed.
    if read_exact_proposal_ref(repo, ref_name)?.is_none() {
        return Ok(false);
    }
    Err(format!(
        "CAS drop failed for {ref_name} (expected {observed_oid}): {}",
        String::from_utf8_lossy(&run.stderr).trim()
    )
    .into())
}

// ── Coalescing TTL/Cap ProposalSweeper ───────────────────────────────────────

#[derive(Default)]
struct BranchSweepCoordState {
    arrivals: u64,
    covered: u64,
    running: bool,
    last_error: Option<String>,
}

struct BranchSweepCoordinator {
    state: Mutex<BranchSweepCoordState>,
    cond: Condvar,
}

impl BranchSweepCoordinator {
    fn new() -> Self {
        Self {
            state: Mutex::new(BranchSweepCoordState::default()),
            cond: Condvar::new(),
        }
    }
}

type BranchSweepMap = Mutex<HashMap<(PathBuf, String), Arc<BranchSweepCoordinator>>>;

fn coordinator_for(repo: &Path, branch_hash: &str) -> Arc<BranchSweepCoordinator> {
    static COORDS: OnceLock<BranchSweepMap> = OnceLock::new();
    let canon = std::fs::canonicalize(repo).unwrap_or_else(|_| repo.to_path_buf());
    let map = COORDS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard
        .entry((canon, branch_hash.to_string()))
        .or_insert_with(|| Arc::new(BranchSweepCoordinator::new()))
        .clone()
}

/// Bounded TTL + per-branch cap sweeper for `refs/gitpulse/proposals/<hash16>/`.
#[derive(Debug, Clone)]
pub struct ProposalSweeper {
    pub ttl: Duration,
    pub max_per_branch: usize,
    pub timeout: Duration,
}

impl Default for ProposalSweeper {
    fn default() -> Self {
        Self {
            ttl: Duration::from_secs(PROPOSAL_TTL_SECS),
            max_per_branch: PROPOSAL_MAX_PER_BRANCH,
            timeout: PROPOSAL_SWEEP_TIMEOUT,
        }
    }
}

impl ProposalSweeper {
    pub fn new(ttl: Duration, max_per_branch: usize, timeout: Duration) -> Self {
        Self {
            ttl,
            max_per_branch,
            timeout,
        }
    }

    /// Coalesced sweep for `branch` using the current wall-clock time.
    /// Guarantees that any caller returning `Ok` was covered by a sweep that
    /// started listing *after* the caller arrived.
    pub fn sweep_branch(&self, repo: &Path, branch: &str) -> Result<SweepReport, CommandError> {
        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::ZERO)
            .as_secs() as i64;
        self.sweep_branch_coalesced_at(repo, branch, now_unix)
    }

    /// Coalesced sweep at an explicit unix timestamp (in seconds).
    pub fn sweep_branch_coalesced_at(
        &self,
        repo: &Path,
        branch: &str,
        now_unix: i64,
    ) -> Result<SweepReport, CommandError> {
        let branch_hash = branch_proposal_hash(branch)?;
        let coord = coordinator_for(repo, &branch_hash);
        let deadline = Instant::now() + self.timeout;

        let ticket = {
            let mut state = coord
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.arrivals = state.arrivals.saturating_add(1);
            let ticket = state.arrivals;
            while state.running {
                if state.covered >= ticket {
                    return match &state.last_error {
                        None => Ok(SweepReport::default()),
                        Some(err) => Err(CommandError::plain(err.clone())),
                    };
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err("Proposal sweep timed out waiting for active sweeper".into());
                }
                let (next_state, wait_res) = coord
                    .cond
                    .wait_timeout(state, remaining)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state = next_state;
                if state.covered >= ticket {
                    return match &state.last_error {
                        None => Ok(SweepReport::default()),
                        Some(err) => Err(CommandError::plain(err.clone())),
                    };
                }
                if wait_res.timed_out() && state.running {
                    return Err("Proposal sweep timed out waiting for active sweeper".into());
                }
            }
            state.running = true;
            state.last_error = None;
            ticket
        };

        let target_watermark = {
            let state = coord
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.arrivals.max(ticket)
        };

        let result = self.sweep_branch_at(repo, branch, now_unix);

        let mut state = coord
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.running = false;
        match &result {
            Ok(_) => {
                state.covered = state.covered.max(target_watermark);
                state.last_error = None;
            }
            Err(err) => {
                state.last_error = Some(err.message().to_string());
            }
        }
        coord.cond.notify_all();
        result
    }

    /// Direct sweep for `branch` at explicit `now_unix` seconds.
    pub fn sweep_branch_at(
        &self,
        repo: &Path,
        branch: &str,
        now_unix: i64,
    ) -> Result<SweepReport, CommandError> {
        self.sweep_branch_with_hook(repo, branch, now_unix, |_, _| {})
    }

    /// Sweeps expired and over-cap proposals for `branch` at `now_unix`,
    /// invoking `before_delete(ref_name, observed_oid)` right before each CAS delete
    /// (used in tests to inject a concurrent overwrite race).
    pub(crate) fn sweep_branch_with_hook(
        &self,
        repo: &Path,
        branch: &str,
        now_unix: i64,
        mut before_delete: impl FnMut(&str, &str),
    ) -> Result<SweepReport, CommandError> {
        let branch_hash = branch_proposal_hash(branch)?;
        let prefix = format!("{PROPOSAL_REF_PREFIX}{branch_hash}/");
        let raw = git_text(
            repo,
            &[
                "for-each-ref",
                "--format=%(refname)%00%(objectname)%00%(objecttype)%00%(symref)%00%(committerdate:unix)",
                &prefix,
            ],
        )?;

        struct Candidate {
            ref_name: String,
            oid: String,
            committer_unix: i64,
        }

        let mut report = SweepReport::default();
        let mut survivors: Vec<Candidate> = Vec::new();
        let ttl_secs = self.ttl.as_secs();

        for line in raw.lines() {
            if line.is_empty() {
                continue;
            }
            let mut parts = line.split('\0');
            let ref_name = parts.next().unwrap_or_default();
            let oid = parts.next().unwrap_or_default().trim();
            let obj_type = parts.next().unwrap_or_default().trim();
            let symref = parts.next().unwrap_or_default().trim();
            let committer_unix_str = parts.next().unwrap_or_default().trim();

            if !symref.is_empty()
                || obj_type != "commit"
                || !is_valid_proposal_ref(ref_name)
                || !is_full_lowercase_oid(oid)
            {
                report.skipped += 1;
                continue;
            }
            let Ok(committer_unix) = committer_unix_str.parse::<i64>() else {
                report.skipped += 1;
                continue;
            };

            let expired =
                now_unix > committer_unix && (now_unix - committer_unix) as u64 > ttl_secs;
            if expired {
                before_delete(ref_name, oid);
                match cas_delete_proposal_ref(repo, ref_name, oid)? {
                    CasDeleteOutcome::Deleted => report.deleted_expired += 1,
                    CasDeleteOutcome::AlreadyGone => report.already_gone += 1,
                    CasDeleteOutcome::Moved => report.cas_conflicts += 1,
                }
            } else {
                survivors.push(Candidate {
                    ref_name: ref_name.to_string(),
                    oid: oid.to_string(),
                    committer_unix,
                });
            }
        }

        // Keep the newest `max_per_branch`; CAS-delete excess oldest proposals.
        survivors.sort_by(|a, b| {
            b.committer_unix
                .cmp(&a.committer_unix)
                .then_with(|| b.oid.cmp(&a.oid))
                .then_with(|| a.ref_name.cmp(&b.ref_name))
        });

        let keep_count = self.max_per_branch.min(survivors.len());
        report.kept = keep_count;
        for excess in survivors.into_iter().skip(keep_count) {
            before_delete(&excess.ref_name, &excess.oid);
            match cas_delete_proposal_ref(repo, &excess.ref_name, &excess.oid)? {
                CasDeleteOutcome::Deleted => report.deleted_excess += 1,
                CasDeleteOutcome::AlreadyGone => report.already_gone += 1,
                CasDeleteOutcome::Moved => report.cas_conflicts += 1,
            }
        }

        Ok(report)
    }

    /// Sweeps (or previews when `dry_run` is true) expired and over-cap proposals
    /// across every branch hash under `refs/gitpulse/proposals/` using current
    /// wall-clock time.
    pub fn sweep_all(&self, repo: &Path, dry_run: bool) -> Result<SweepReport, CommandError> {
        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::ZERO)
            .as_secs() as i64;
        self.sweep_all_at(repo, now_unix, dry_run)
    }

    /// Sweeps (or previews when `dry_run` is true) expired and over-cap proposals
    /// across every branch hash under `refs/gitpulse/proposals/` at explicit `now_unix`.
    pub fn sweep_all_at(
        &self,
        repo: &Path,
        now_unix: i64,
        dry_run: bool,
    ) -> Result<SweepReport, CommandError> {
        self.sweep_all_with_hook(repo, now_unix, dry_run, None, None, |_, _| {})
    }

    /// Sweeps (or previews when `dry_run` is true) expired and over-cap proposals
    /// across every branch hash under `refs/gitpulse/proposals/`, respecting
    /// optional cancellation and wall-clock deadline and invoking `before_delete`
    /// right before each CAS delete.
    pub(crate) fn sweep_all_with_hook(
        &self,
        repo: &Path,
        now_unix: i64,
        dry_run: bool,
        cancel: Option<&dyn ProcessObserver>,
        deadline: Option<Instant>,
        mut before_delete: impl FnMut(&str, &str),
    ) -> Result<SweepReport, CommandError> {
        if cancel.is_some_and(ProcessObserver::cancelled) {
            return Err("Cleanup cancelled".into());
        }
        if deadline.is_some_and(|limit| Instant::now() >= limit) {
            return Ok(SweepReport::default());
        }

        let raw = git_text(
            repo,
            &[
                "for-each-ref",
                "--format=%(refname)%00%(objectname)%00%(objecttype)%00%(symref)%00%(committerdate:unix)",
                PROPOSAL_REF_PREFIX,
            ],
        )?;

        struct Candidate {
            ref_name: String,
            oid: String,
            committer_unix: i64,
        }

        let mut report = SweepReport::default();
        let mut expired_candidates: Vec<Candidate> = Vec::new();
        let mut by_branch: BTreeMap<String, Vec<Candidate>> = BTreeMap::new();
        let ttl_secs = self.ttl.as_secs();

        for line in raw.lines() {
            if line.is_empty() {
                continue;
            }
            let mut parts = line.split('\0');
            let ref_name = parts.next().unwrap_or_default();
            let oid = parts.next().unwrap_or_default().trim();
            let obj_type = parts.next().unwrap_or_default().trim();
            let symref = parts.next().unwrap_or_default().trim();
            let committer_unix_str = parts.next().unwrap_or_default().trim();

            if !symref.is_empty()
                || obj_type != "commit"
                || !is_valid_proposal_ref(ref_name)
                || !is_full_lowercase_oid(oid)
            {
                report.skipped += 1;
                continue;
            }
            let Ok(committer_unix) = committer_unix_str.parse::<i64>() else {
                report.skipped += 1;
                continue;
            };
            let Some(branch_hash) = ref_name
                .strip_prefix(PROPOSAL_REF_PREFIX)
                .and_then(|rest| rest.split_once('/'))
                .map(|(hash, _)| hash.to_string())
            else {
                report.skipped += 1;
                continue;
            };

            let expired =
                now_unix > committer_unix && (now_unix - committer_unix) as u64 > ttl_secs;
            let candidate = Candidate {
                ref_name: ref_name.to_string(),
                oid: oid.to_string(),
                committer_unix,
            };
            if expired {
                expired_candidates.push(candidate);
            } else {
                by_branch.entry(branch_hash).or_default().push(candidate);
            }
        }

        let mut excess_candidates: Vec<Candidate> = Vec::new();
        for mut survivors in by_branch.into_values() {
            survivors.sort_by(|a, b| {
                b.committer_unix
                    .cmp(&a.committer_unix)
                    .then_with(|| b.oid.cmp(&a.oid))
                    .then_with(|| a.ref_name.cmp(&b.ref_name))
            });
            let keep_count = self.max_per_branch.min(survivors.len());
            report.kept += keep_count;
            excess_candidates.extend(survivors.into_iter().skip(keep_count));
        }

        if dry_run {
            report.deleted_expired = expired_candidates.len();
            report.deleted_excess = excess_candidates.len();
            return Ok(report);
        }

        for candidate in expired_candidates {
            if cancel.is_some_and(ProcessObserver::cancelled) {
                return Err("Cleanup cancelled".into());
            }
            if deadline.is_some_and(|limit| Instant::now() >= limit) {
                return Ok(report);
            }
            before_delete(&candidate.ref_name, &candidate.oid);
            match cas_delete_proposal_ref(repo, &candidate.ref_name, &candidate.oid)? {
                CasDeleteOutcome::Deleted => report.deleted_expired += 1,
                CasDeleteOutcome::AlreadyGone => report.already_gone += 1,
                CasDeleteOutcome::Moved => report.cas_conflicts += 1,
            }
        }

        for excess in excess_candidates {
            if cancel.is_some_and(ProcessObserver::cancelled) {
                return Err("Cleanup cancelled".into());
            }
            if deadline.is_some_and(|limit| Instant::now() >= limit) {
                return Ok(report);
            }
            before_delete(&excess.ref_name, &excess.oid);
            match cas_delete_proposal_ref(repo, &excess.ref_name, &excess.oid)? {
                CasDeleteOutcome::Deleted => report.deleted_excess += 1,
                CasDeleteOutcome::AlreadyGone => report.already_gone += 1,
                CasDeleteOutcome::Moved => report.cas_conflicts += 1,
            }
        }

        Ok(report)
    }
}

enum CasDeleteOutcome {
    Deleted,
    AlreadyGone,
    Moved,
}

/// CAS-safe delete equivalent to `OldOID = observed_oid, NewOID = ZeroOID`.
/// Leaves any newer concurrent overwrite intact if the ref already moved.
fn cas_delete_proposal_ref(
    repo: &Path,
    ref_name: &str,
    observed_oid: &str,
) -> Result<CasDeleteOutcome, CommandError> {
    let zero_oid = absent_oid_for_len(observed_oid.len());
    let stdin = format!("update {ref_name}\0{zero_oid}\0{observed_oid}\0");
    let run = git_captured_with_stdin(
        repo,
        &["update-ref", "--no-deref", "--stdin", "-z"],
        stdin.as_bytes(),
    )?
    .require_complete("git update-ref --stdin")?;
    if run.success {
        return Ok(CasDeleteOutcome::Deleted);
    }
    match read_exact_proposal_ref(repo, ref_name) {
        Ok(None) => Ok(CasDeleteOutcome::AlreadyGone),
        Ok(Some((current_oid, _))) if current_oid != observed_oid => Ok(CasDeleteOutcome::Moved),
        Ok(Some(_)) => Err(format!(
            "Failed deleting proposal ref {ref_name}: {}",
            String::from_utf8_lossy(&run.stderr).trim()
        )
        .into()),
        Err(_) => Ok(CasDeleteOutcome::Moved),
    }
}

// ── Quarantined Merge-Tree Conflict Inspection ───────────────────────────────

/// Inspects a 3-way merge `(ours_commit, theirs_commit)` inside an isolated
/// [`ObjectQuarantine`], extracting [`ConflictFileKey`]s, conflict stages, and
/// conflict-marked file bytes without mutating the repository's ODB, index, or
/// working tree.
pub(crate) fn inspect_merge_conflicts_quarantined(
    repo: &Path,
    ours_commit: &str,
    theirs_commit: &str,
) -> Result<QuarantinedMergeInspection, CommandError> {
    inspect_merge_conflicts_quarantined_with_blobs(repo, ours_commit, theirs_commit, true)
}

/// Same as [`inspect_merge_conflicts_quarantined`], optionally skipping merged
/// conflict blob reads when callers only need conflict keys and stage entries.
pub(crate) fn inspect_merge_conflicts_quarantined_with_blobs(
    repo: &Path,
    ours_commit: &str,
    theirs_commit: &str,
    include_conflict_blobs: bool,
) -> Result<QuarantinedMergeInspection, CommandError> {
    if !is_full_oid(ours_commit) || !is_full_oid(theirs_commit) {
        return Err("Merge operands must be full commit OIDs".into());
    }
    let quarantine = ObjectQuarantine::new(repo).map_err(|e| CommandError::plain(e.to_string()))?;
    let alternates = quarantine_alternates(repo)?;
    let deadline = Instant::now() + DEFAULT_TIMEOUT;

    let run = without_lazy_fetch(|| {
        quarantine.run(
            repo,
            &[
                "merge-tree",
                "--write-tree",
                "--no-messages",
                "-z",
                ours_commit,
                theirs_commit,
            ],
            deadline,
        )
    })
    .map_err(|e| CommandError::plain(e.to_string()))?;

    if !matches!(run.status_code, 0 | 1) {
        return Err(format!(
            "git merge-tree exited {}: {}",
            run.status_code,
            String::from_utf8_lossy(&run.stderr).trim()
        )
        .into());
    }

    let mut fields = run.stdout.split(|&b| b == 0);
    let tree_raw = fields.next().unwrap_or_default();
    let merged_tree_oid = String::from_utf8_lossy(tree_raw).trim().to_string();
    if !is_full_lowercase_oid(&merged_tree_oid) {
        return Err(format!("merge-tree returned invalid tree OID {merged_tree_oid:?}").into());
    }

    if run.status_code == 0 {
        return Ok(QuarantinedMergeInspection {
            clean: true,
            merged_tree_oid,
            conflicts: Vec::new(),
        });
    }

    let mut per_path: BTreeMap<String, Vec<MergeStageEntry>> = BTreeMap::new();
    for field in fields {
        if field.is_empty() {
            break;
        }
        let Some(tab) = field.iter().position(|&b| b == b'\t') else {
            return Err("Malformed stage field in merge-tree output".into());
        };
        let header = std::str::from_utf8(&field[..tab])
            .map_err(|e| format!("Invalid UTF-8 in merge-tree stage header: {e}"))?;
        let path = std::str::from_utf8(&field[tab + 1..])
            .map_err(|e| format!("Invalid UTF-8 in merge-tree conflicted path: {e}"))?;
        let mut parts = header.split(' ');
        let mode = parts.next().unwrap_or_default();
        let oid = parts.next().unwrap_or_default();
        let stage: u8 = parts
            .next()
            .unwrap_or_default()
            .parse()
            .map_err(|_| "Invalid conflict stage number in merge-tree output")?;
        if !(1..=3).contains(&stage) || !is_full_lowercase_oid(oid) {
            return Err(format!("Invalid stage entry in merge-tree output: {header}").into());
        }
        per_path
            .entry(path.to_string())
            .or_default()
            .push(MergeStageEntry {
                stage,
                mode: mode.to_string(),
                oid: oid.to_string(),
            });
    }

    let mut blob_results: HashMap<String, (Option<String>, Option<Vec<u8>>)> =
        if include_conflict_blobs && !per_path.is_empty() {
            let paths: Vec<&str> = per_path.keys().map(String::as_str).collect();
            read_blobs_from_quarantined_tree_batch(
                repo,
                &quarantine,
                &alternates,
                &merged_tree_oid,
                &paths,
            )?
        } else {
            HashMap::new()
        };

    let mut conflicts = Vec::with_capacity(per_path.len());
    for (path, mut stages) in per_path {
        stages.sort_by_key(|s| s.stage);
        let find_stage = |num: u8| -> (&str, &str) {
            stages
                .iter()
                .find(|s| s.stage == num)
                .map(|s| (s.oid.as_str(), s.mode.as_str()))
                .unwrap_or(("", ""))
        };
        let (base_oid, base_mode) = find_stage(1);
        let (ours_oid, ours_mode) = find_stage(2);
        let (theirs_oid, theirs_mode) = find_stage(3);
        let key = ConflictFileKey::new(
            path.clone(),
            base_oid,
            ours_oid,
            theirs_oid,
            base_mode,
            ours_mode,
            theirs_mode,
        );

        let (conflict_blob_mode, conflict_blob_bytes) =
            blob_results.remove(&path).unwrap_or((None, None));

        conflicts.push(ExtractedConflictFile {
            key,
            stages,
            conflict_blob_bytes,
            conflict_blob_mode,
        });
    }

    Ok(QuarantinedMergeInspection {
        clean: false,
        merged_tree_oid,
        conflicts,
    })
}

/// Per requested path: the tree entry's mode and the blob's bytes, each absent
/// when the path or its blob is not in the quarantined tree.
type QuarantinedBlobs = HashMap<String, (Option<String>, Option<Vec<u8>>)>;

fn read_blobs_from_quarantined_tree_batch(
    repo: &Path,
    quarantine: &ObjectQuarantine,
    alternates: &OsStr,
    tree_oid: &str,
    rel_paths: &[&str],
) -> Result<QuarantinedBlobs, CommandError> {
    struct QuarantinedTreeEntry {
        mode: String,
        blob_oid: Option<(String, usize)>,
    }

    let wanted: HashSet<&str> = rel_paths.iter().copied().collect();
    let mut tree_entries: HashMap<String, QuarantinedTreeEntry> =
        HashMap::with_capacity(rel_paths.len());

    for path_chunk in rel_paths.chunks(LS_TREE_PATHSPEC_CHUNK) {
        let deadline = Instant::now() + DEFAULT_TIMEOUT;
        let literals: Vec<String> = path_chunk
            .iter()
            .map(|rel_path| format!(":(literal){rel_path}"))
            .collect();
        let mut args: Vec<&str> = Vec::with_capacity(6 + literals.len());
        args.extend(["ls-tree", "-r", "-l", "-z", tree_oid, "--"]);
        for literal in &literals {
            args.push(literal.as_str());
        }
        let ls = without_lazy_fetch(|| quarantine.run(repo, &args, deadline))
            .map_err(|e| CommandError::plain(e.to_string()))?;
        if !ls.success {
            return Err(format!(
                "Failed reading merged tree entries for {tree_oid}: {}",
                String::from_utf8_lossy(&ls.stderr).trim()
            )
            .into());
        }

        for record in ls.stdout.split(|&b| b == 0).filter(|r| !r.is_empty()) {
            let Some(tab) = record.iter().position(|&b| b == b'\t') else {
                return Err("Malformed ls-tree output for merged tree".into());
            };
            let meta = std::str::from_utf8(&record[..tab])
                .map_err(|e| format!("Invalid UTF-8 in ls-tree header: {e}"))?;
            let path = std::str::from_utf8(&record[tab + 1..])
                .map_err(|e| format!("Invalid UTF-8 in ls-tree path: {e}"))?;
            if !wanted.contains(path) {
                continue;
            }
            let mut parts = meta.split_whitespace();
            let mode = parts.next().unwrap_or_default().to_string();
            let obj_type = parts.next().unwrap_or_default();
            let oid = parts.next().unwrap_or_default();
            let size_str = parts.next().unwrap_or_default();
            if obj_type != "blob" || !is_full_lowercase_oid(oid) {
                tree_entries.insert(
                    path.to_string(),
                    QuarantinedTreeEntry {
                        mode,
                        blob_oid: None,
                    },
                );
                continue;
            }
            let size: usize = size_str
                .parse()
                .map_err(|_| format!("Invalid merged conflict blob size for {path}"))?;
            if size > MAX_PROPOSAL_FILE_BYTES {
                return Err(format!(
                    "Merged conflict blob for {path} exceeds {MAX_PROPOSAL_FILE_BYTES} bytes"
                )
                .into());
            }
            tree_entries.insert(
                path.to_string(),
                QuarantinedTreeEntry {
                    mode,
                    blob_oid: Some((oid.to_string(), size)),
                },
            );
        }
    }

    let mut oid_sizes: Vec<(String, usize)> = Vec::new();
    for path in rel_paths {
        if let Some(entry) = tree_entries.get(*path) {
            if let Some((oid, size)) = &entry.blob_oid {
                oid_sizes.push((oid.clone(), *size));
            }
        }
    }

    let chunks = chunk_oids_by_size(&oid_sizes, PROPOSAL_BATCH_BYTE_BUDGET);
    let mut blobs: HashMap<String, Vec<u8>> = HashMap::with_capacity(oid_sizes.len());
    for chunk in chunks {
        let mut query = String::new();
        for oid in &chunk {
            query.push_str(oid);
            query.push('\n');
        }
        let stdout = without_lazy_fetch(|| {
            run_quarantined_with_stdin(
                repo,
                quarantine,
                alternates,
                &["cat-file", "--batch"],
                query.as_bytes(),
                DEFAULT_TIMEOUT,
            )
        })?;
        let questions: Vec<&str> = chunk.iter().map(String::as_str).collect();
        let mut answers: HashMap<String, Result<Vec<u8>, CommandError>> =
            HashMap::with_capacity(chunk.len());
        read_batch_answers(
            &stdout,
            &questions,
            BatchObject {
                kind: "blob",
                noun: "merged conflict blob",
            },
            &|bytes| bytes.to_vec(),
            None,
            &mut answers,
        );
        for oid in chunk {
            let bytes = answers
                .remove(&oid)
                .ok_or_else(|| format!("Missing batch answer for merged conflict blob {oid}"))??;
            blobs.insert(oid, bytes);
        }
    }

    let mut results: HashMap<String, (Option<String>, Option<Vec<u8>>)> =
        HashMap::with_capacity(rel_paths.len());
    for path in rel_paths {
        if let Some(entry) = tree_entries.remove(*path) {
            let bytes = match entry.blob_oid {
                Some((oid, _)) => Some(
                    blobs
                        .get(&oid)
                        .ok_or_else(|| format!("Missing merged conflict blob {oid} for {path}"))?
                        .clone(),
                ),
                None => None,
            };
            results.insert((*path).to_string(), (Some(entry.mode), bytes));
        }
    }
    Ok(results)
}

/// Extracts [`ConflictFileKey`] entries for `(ours_commit, theirs_commit)` in a
/// quarantined `merge-tree` without mutating the repository or working tree.
pub fn extract_conflict_keys(
    repo: &Path,
    ours_commit: &str,
    theirs_commit: &str,
) -> Result<Vec<ConflictFileKey>, CommandError> {
    let inspection =
        inspect_merge_conflicts_quarantined_with_blobs(repo, ours_commit, theirs_commit, false)?;
    Ok(inspection.conflicts.into_iter().map(|c| c.key).collect())
}

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;
    use std::fs;

    fn init_test_repo() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::TempDir::new().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        crate::test_support::git_in(&repo, &["config", "user.name", "Test"]);
        crate::test_support::git_in(&repo, &["config", "user.email", "test@example.com"]);
        crate::test_support::git_in(&repo, &["config", "commit.gpgsign", "false"]);
        crate::test_support::trust_repo(&repo);
        (dir, repo)
    }

    fn commit_file(repo: &Path, path: &str, content: &str, msg: &str) -> String {
        if let Some(parent) = repo.join(path).parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(repo.join(path), content).unwrap();
        crate::test_support::git_in(repo, &["add", path]);
        crate::test_support::git_in(repo, &["commit", "-m", msg]);
        git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string()
    }

    fn setup_conflict_pair(repo: &Path) -> (String, String, String) {
        let base = commit_file(repo, "shared.txt", "line1\nbase\nline3\n", "base");
        crate::test_support::git_in(repo, &["checkout", "-b", "feat"]);
        let feat = commit_file(repo, "shared.txt", "line1\ntheirs\nline3\n", "feat");
        crate::test_support::git_in(repo, &["checkout", "main"]);
        let tip = commit_file(repo, "shared.txt", "line1\nours\nline3\n", "ours");
        (base, tip, feat)
    }

    #[test]
    fn create_list_read_and_drop_proposal_ref() {
        let (_dir, repo) = init_test_repo();
        let (_base, tip, feat) = setup_conflict_pair(&repo);

        // Create proposal with nested path and a trailer containing newline injection attempt.
        let summary = create_proposal(
            &repo,
            &CreateProposalRequest {
                branch: "main".to_string(),
                tip_oid: tip.clone(),
                source_commit_oid: feat.clone(),
                resolver: "dual-model".to_string(),
                requested_by: "agent-a\nFake-Trailer: injected".to_string(),
                files: vec![
                    ProposedFileInput {
                        path: "shared.txt".to_string(),
                        mode: "100644".to_string(),
                        bytes: b"line1\nresolved\nline3\n".to_vec(),
                    },
                    ProposedFileInput {
                        path: "nested/dir/extra.txt".to_string(),
                        mode: "100755".to_string(),
                        bytes: b"#!/bin/sh\necho ok\n".to_vec(),
                    },
                ],
                expected_old_oid: None,
            },
        )
        .expect("create_proposal");

        let expected_hash = branch_proposal_hash("main").unwrap();
        assert_eq!(expected_hash.len(), 16);
        assert_eq!(
            summary.ref_name,
            format!("refs/gitpulse/proposals/{expected_hash}/{feat}")
        );
        assert!(is_valid_proposal_ref(&summary.ref_name));
        assert_eq!(summary.tip_oid, tip);
        assert_eq!(summary.source_commit_oid, feat);
        assert_eq!(summary.resolver, "dual-model");
        assert!(
            !summary.requested_by.contains('\n'),
            "newline must be escaped: {:?}",
            summary.requested_by
        );

        // Verify 2 parents [tip, source_commit_oid], sparse tree (ONLY proposed files), and no raw injected trailer.
        let commit_raw =
            git_text(&repo, &["cat-file", "commit", &summary.proposal_commit_oid]).unwrap();
        let parent_lines: Vec<&str> = commit_raw
            .lines()
            .filter(|l| l.starts_with("parent "))
            .collect();
        assert_eq!(
            parent_lines,
            vec![format!("parent {tip}"), format!("parent {feat}")]
        );
        assert!(
            !commit_raw.lines().any(|l| l.starts_with("Fake-Trailer:")),
            "injected trailer leaked into commit:\n{commit_raw}"
        );

        // List proposals for branch and globally.
        let listed = list_proposals(&repo, Some("main")).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].proposal_commit_oid, summary.proposal_commit_oid);
        assert_eq!(list_proposals(&repo, None).unwrap().len(), 1);

        // Read proposal package back.
        let pkg = read_proposal(&repo, "main", &feat)
            .unwrap()
            .expect("proposal must exist");
        assert_eq!(pkg.summary.proposal_commit_oid, summary.proposal_commit_oid);
        assert_eq!(pkg.files.len(), 2);
        assert_eq!(pkg.files[0].path, "nested/dir/extra.txt");
        assert_eq!(pkg.files[0].mode, "100755");
        assert_eq!(pkg.files[1].path, "shared.txt");
        assert_eq!(pkg.files[1].bytes, b"line1\nresolved\nline3\n");

        // Idempotent drop on land.
        assert!(drop_proposal(&repo, "main", &feat).unwrap());
        assert!(!drop_proposal(&repo, "main", &feat).unwrap());
        assert!(read_proposal(&repo, "main", &feat).unwrap().is_none());
    }

    #[test]
    fn trailer_validation_rejects_control_and_line_separators() {
        for bad in [
            "",
            "   ",
            "a\nb",
            "a\rb",
            "a\tb",
            "a\0b",
            "a\u{0085}b",
            "a\u{2028}b",
            "a\u{2029}b",
            "a\x1bb",
            "a\x7fb",
        ] {
            assert!(
                validate_trailer_value(bad).is_err(),
                "expected rejection for {bad:?}"
            );
        }
        assert_eq!(
            validate_trailer_value("alice (gpt-5)").unwrap(),
            "alice (gpt-5)"
        );
    }

    #[test]
    fn conflict_file_key_reused_after_unrelated_commit_lands_on_main() {
        let (_dir, repo) = init_test_repo();
        let (_base, tip1, feat) = setup_conflict_pair(&repo);

        let keys_before = extract_conflict_keys(&repo, &tip1, &feat).unwrap();
        assert_eq!(keys_before.len(), 1);
        let key1 = keys_before[0].clone();

        let mut cache = ConflictVerdictCache::new();
        cache.insert_verdict(FileResolutionVerdict::proposed_by_model(
            key1.clone(),
            Some("100644".to_string()),
            Some(b"line1\nresolved\nline3\n".to_vec()),
        ));

        // Land an unrelated commit onto main (tip1 -> tip2).
        let tip2 = commit_file(&repo, "unrelated.txt", "unrelated change\n", "unrelated");
        assert_ne!(tip1, tip2);

        let keys_after = extract_conflict_keys(&repo, &tip2, &feat).unwrap();
        assert_eq!(keys_after.len(), 1);
        let key2 = keys_after[0].clone();

        // Key is identical despite tip move, so cached verdict is reused!
        assert_eq!(key1, key2);
        cache.set_current(&keys_after);
        let reused = cache.get_current(&key2).expect("verdict must be reused");
        assert_eq!(
            reused.resolved_bytes.as_deref(),
            Some(b"line1\nresolved\nline3\n".as_slice())
        );

        // If a commit on main DOES touch shared.txt (tip2 -> tip3), key changes and old verdict is ignored.
        let tip3 = commit_file(
            &repo,
            "shared.txt",
            "line1\nours-v2\nline3\n",
            "touch shared",
        );
        let keys_changed = extract_conflict_keys(&repo, &tip3, &feat).unwrap();
        assert_eq!(keys_changed.len(), 1);
        assert_ne!(keys_changed[0], key1);
        cache.set_current(&keys_changed);
        assert!(cache.get_current(&key1).is_none());
        assert!(cache.get_current(&keys_changed[0]).is_none());
    }

    #[test]
    fn sweeper_enforces_max_per_branch_and_ttl_with_cas_safety() {
        let (_dir, repo) = init_test_repo();
        let (_base, tip, _feat) = setup_conflict_pair(&repo);

        // Create 22 distinct source commits and proposals for branch "main".
        let mut commits = Vec::new();
        for i in 0..22 {
            crate::test_support::git_in(&repo, &["checkout", "-q", "-b", &format!("p-{i}"), &tip]);
            let c = commit_file(
                &repo,
                "shared.txt",
                &format!("line1\nv{i}\nline3\n"),
                &format!("c{i}"),
            );
            commits.push(c);
        }
        crate::test_support::git_in(&repo, &["checkout", "-q", "main"]);

        let mut refs_and_times = Vec::new();
        for (i, c) in commits.iter().enumerate() {
            let summary = create_proposal(
                &repo,
                &CreateProposalRequest {
                    branch: "main".to_string(),
                    tip_oid: tip.clone(),
                    source_commit_oid: c.clone(),
                    resolver: "model".to_string(),
                    requested_by: format!("agent-{i}"),
                    files: vec![ProposedFileInput {
                        path: "shared.txt".to_string(),
                        mode: "100644".to_string(),
                        bytes: format!("resolved-{i}\n").into_bytes(),
                    }],
                    expected_old_oid: None,
                },
            )
            .unwrap();
            refs_and_times.push(summary);
        }
        assert_eq!(list_proposals(&repo, Some("main")).unwrap().len(), 22);

        // 1. Test CAS-safe delete during sweep: overwrite the first excess target concurrently
        // right before the sweeper deletes it, and assert the newer overwrite survives!
        let sweeper = ProposalSweeper::default();
        let now_within_ttl = refs_and_times.last().unwrap().committer_unix + 60;
        let mut raced_ref: Option<String> = None;
        let mut raced_new_oid: Option<String> = None;

        let report = sweeper
            .sweep_branch_with_hook(&repo, "main", now_within_ttl, |ref_name, _observed_oid| {
                if raced_ref.is_none() {
                    let src_oid = ref_name.rsplit('/').next().unwrap().to_string();
                    let updated = create_proposal(
                        &repo,
                        &CreateProposalRequest {
                            branch: "main".to_string(),
                            tip_oid: tip.clone(),
                            source_commit_oid: src_oid,
                            resolver: "concurrent-overwriter".to_string(),
                            requested_by: "racer".to_string(),
                            files: vec![ProposedFileInput {
                                path: "shared.txt".to_string(),
                                mode: "100644".to_string(),
                                bytes: b"fresh-concurrent-overwrite\n".to_vec(),
                            }],
                            expected_old_oid: None,
                        },
                    )
                    .unwrap();
                    raced_ref = Some(ref_name.to_string());
                    raced_new_oid = Some(updated.proposal_commit_oid);
                }
            })
            .unwrap();

        assert_eq!(
            report.cas_conflicts, 1,
            "expected 1 CAS conflict: {report:?}"
        );
        assert_eq!(
            report.deleted_excess, 1,
            "expected 1 other excess deleted: {report:?}"
        );
        assert_eq!(report.kept, 20);

        // The concurrently overwritten ref MUST remain intact with its new commit OID!
        let raced_ref = raced_ref.unwrap();
        let pkg = read_proposal_by_ref(&repo, &raced_ref)
            .unwrap()
            .expect("concurrent overwrite must survive CAS delete");
        assert_eq!(Some(pkg.summary.proposal_commit_oid), raced_new_oid);
        assert_eq!(pkg.files[0].bytes, b"fresh-concurrent-overwrite\n");

        // Second sweep (without race) settles to exact MaxPerBranch = 20.
        let report2 = sweeper
            .sweep_branch_at(&repo, "main", now_within_ttl)
            .unwrap();
        assert_eq!(report2.deleted_excess, 1);
        assert_eq!(report2.kept, 20);
        assert_eq!(list_proposals(&repo, Some("main")).unwrap().len(), 20);

        // 2. Test 7d TTL expiry: at min_created + 7d - 1s nothing expires; at max_created + 7d + 1s all 20 expire.
        let remaining_proposals = list_proposals(&repo, Some("main")).unwrap();
        let min_created = remaining_proposals
            .iter()
            .map(|p| p.committer_unix)
            .min()
            .unwrap();
        let max_created = remaining_proposals
            .iter()
            .map(|p| p.committer_unix)
            .max()
            .unwrap();
        let just_before_ttl = min_created + PROPOSAL_TTL_SECS as i64 - 1;
        let pre_ttl = sweeper
            .sweep_branch_at(&repo, "main", just_before_ttl)
            .unwrap();
        assert_eq!(pre_ttl.deleted_expired, 0);
        assert_eq!(list_proposals(&repo, Some("main")).unwrap().len(), 20);

        let past_ttl = max_created + PROPOSAL_TTL_SECS as i64 + 1;
        let post_ttl = sweeper.sweep_branch_at(&repo, "main", past_ttl).unwrap();
        assert_eq!(post_ttl.deleted_expired, 20);
        assert_eq!(list_proposals(&repo, Some("main")).unwrap().len(), 0);
    }

    #[test]
    fn decide_land_enforces_tree_oid_and_hold_invariants() {
        let key = ConflictFileKey::new(
            "a.txt",
            "1".repeat(40),
            "2".repeat(40),
            "3".repeat(40),
            "100644",
            "100644",
            "100644",
        );
        let tree_a = "a".repeat(40);
        let tree_b = "b".repeat(40);

        // 1. Missing answer -> blocked.
        let d = decide_land(&LandDecisionInput {
            answer: None,
            candidate_tree_oid: &tree_a,
            verified_tree_oid: Some(&tree_a),
            verify_required: false,
        });
        assert!(!d.allowed);

        // 2. Model-originated proposal WITHOUT verified_tree -> blocked.
        let model_answer = LandAnswer {
            files: vec![FileResolutionVerdict::proposed_by_model(
                key.clone(),
                None,
                None,
            )],
        };
        let d = decide_land(&LandDecisionInput {
            answer: Some(&model_answer),
            candidate_tree_oid: &tree_a,
            verified_tree_oid: None,
            verify_required: false,
        });
        assert!(!d.allowed);
        assert!(d.proposes);

        // 3. Model-originated resolution with MISMATCHED verified_tree -> blocked.
        let d = decide_land(&LandDecisionInput {
            answer: Some(&model_answer),
            candidate_tree_oid: &tree_a,
            verified_tree_oid: Some(&tree_b),
            verify_required: false,
        });
        assert!(!d.allowed);

        // 4. Model-originated resolution with EXACT matching tree_oid -> allowed.
        let d = decide_land(&LandDecisionInput {
            answer: Some(&model_answer),
            candidate_tree_oid: &tree_a,
            verified_tree_oid: Some(&tree_a),
            verify_required: false,
        });
        assert!(d.allowed);
        assert!(d.proposes);

        // 5. Held resolution (dual-model disagreement) -> NEVER auto-lands EVEN IF verified tree matches!
        let held_answer = LandAnswer {
            files: vec![FileResolutionVerdict::held(
                key.clone(),
                ResolutionOrigin::Model,
                "dual-model disagreement",
            )],
        };
        let d = decide_land(&LandDecisionInput {
            answer: Some(&held_answer),
            candidate_tree_oid: &tree_a,
            verified_tree_oid: Some(&tree_a),
            verify_required: false,
        });
        assert!(!d.allowed);

        // 6. Rule-originated resolved with verify_required=false -> allowed without verification.
        let rule_answer = LandAnswer {
            files: vec![FileResolutionVerdict::resolved_by_rule(
                key.clone(),
                None,
                None,
            )],
        };
        let d = decide_land(&LandDecisionInput {
            answer: Some(&rule_answer),
            candidate_tree_oid: &tree_a,
            verified_tree_oid: None,
            verify_required: false,
        });
        assert!(d.allowed);
        assert!(!d.proposes);

        // 7. Rule-originated resolved with verify_required=true requires matching tree OID.
        let d = decide_land(&LandDecisionInput {
            answer: Some(&rule_answer),
            candidate_tree_oid: &tree_a,
            verified_tree_oid: None,
            verify_required: true,
        });
        assert!(!d.allowed);

        // 8. Unresolved file -> blocked even with matching tree OID.
        let unresolved_answer = LandAnswer {
            files: vec![FileResolutionVerdict::unresolved(
                key,
                ResolutionOrigin::Rule,
            )],
        };
        let d = decide_land(&LandDecisionInput {
            answer: Some(&unresolved_answer),
            candidate_tree_oid: &tree_a,
            verified_tree_oid: Some(&tree_a),
            verify_required: true,
        });
        assert!(!d.allowed);
    }

    #[test]
    fn batched_list_read_and_quarantined_inspect_stay_within_spawn_ceilings() {
        use crate::engine::process::spawn_log;

        let (_dir, repo) = init_test_repo();

        // Create a 16-file conflict between `main` and `feat`.
        for i in 0..16 {
            fs::write(
                repo.join(format!("dir_{}/file_{i:02}.txt", i % 4)),
                format!("header\nbase-{i}\nfooter\n"),
            )
            .or_else(|_| {
                fs::create_dir_all(repo.join(format!("dir_{}", i % 4)))?;
                fs::write(
                    repo.join(format!("dir_{}/file_{i:02}.txt", i % 4)),
                    format!("header\nbase-{i}\nfooter\n"),
                )
            })
            .unwrap();
        }
        crate::test_support::git_in(&repo, &["add", "."]);
        crate::test_support::git_in(&repo, &["commit", "-q", "-m", "base"]);

        crate::test_support::git_in(&repo, &["checkout", "-q", "-b", "feat"]);
        for i in 0..16 {
            fs::write(
                repo.join(format!("dir_{}/file_{i:02}.txt", i % 4)),
                format!("header\ntheirs-{i}\nfooter\n"),
            )
            .unwrap();
        }
        crate::test_support::git_in(&repo, &["add", "."]);
        crate::test_support::git_in(&repo, &["commit", "-q", "-m", "feat"]);
        let feat_oid = git_text(&repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        crate::test_support::git_in(&repo, &["checkout", "-q", "main"]);
        for i in 0..16 {
            fs::write(
                repo.join(format!("dir_{}/file_{i:02}.txt", i % 4)),
                format!("header\nours-{i}\nfooter\n"),
            )
            .unwrap();
        }
        crate::test_support::git_in(&repo, &["add", "."]);
        crate::test_support::git_in(&repo, &["commit", "-q", "-m", "ours"]);
        let tip_oid = git_text(&repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        // Create the 16-file proposal.
        let mut proposed_files = Vec::with_capacity(16);
        for i in 0..16 {
            proposed_files.push(ProposedFileInput {
                path: format!("dir_{}/file_{i:02}.txt", i % 4),
                mode: "100644".to_string(),
                bytes: format!("header\nresolved-{i}\nfooter\n").into_bytes(),
            });
        }
        let multi_summary = create_proposal(
            &repo,
            &CreateProposalRequest {
                branch: "main".to_string(),
                tip_oid: tip_oid.clone(),
                source_commit_oid: feat_oid.clone(),
                resolver: "batch-test".to_string(),
                requested_by: "tester".to_string(),
                files: proposed_files,
                expected_old_oid: None,
            },
        )
        .unwrap();

        // Create 11 more active proposals (12 total) + 1 non-commit blob ref to test `skipped`.
        for i in 0..11 {
            crate::test_support::git_in(
                &repo,
                &["checkout", "-q", "-b", &format!("extra-{i}"), &tip_oid],
            );
            let src = commit_file(
                &repo,
                "extra.txt",
                &format!("extra-{i}\n"),
                &format!("extra-{i}"),
            );
            create_proposal(
                &repo,
                &CreateProposalRequest {
                    branch: "main".to_string(),
                    tip_oid: tip_oid.clone(),
                    source_commit_oid: src,
                    resolver: "batch-test".to_string(),
                    requested_by: format!("agent-{i}"),
                    files: vec![ProposedFileInput {
                        path: "extra.txt".to_string(),
                        mode: "100644".to_string(),
                        bytes: format!("resolved-extra-{i}\n").into_bytes(),
                    }],
                    expected_old_oid: None,
                },
            )
            .unwrap();
        }
        crate::test_support::git_in(&repo, &["checkout", "-q", "main"]);
        let bad_blob = git_text(&repo, &["hash-object", "-w", "--stdin"]).unwrap_or_default();
        let _ = bad_blob;
        let bad_ref = format!(
            "{PROPOSAL_REF_PREFIX}{}/{}",
            branch_proposal_hash("main").unwrap(),
            "a".repeat(tip_oid.len())
        );
        crate::test_support::git_in(&repo, &["update-ref", &bad_ref, &multi_summary.tree_oid]);

        // 1. list_proposals_report over 12 valid + 1 invalid ref: <= 2 Git spawns.
        let before = spawn_log::spawns_in(&repo).len();
        let report = list_proposals_report(&repo, None).unwrap();
        let list_spawns = spawn_log::spawns_in(&repo).len() - before;
        assert_eq!(report.proposals.len(), 12);
        assert_eq!(report.skipped, 1);
        assert!(
            list_spawns <= 2,
            "list_proposals_report spawned {list_spawns} Git processes (ceiling: 2)"
        );

        // 2. read_proposal_by_ref over 16 files: <= 4 Git spawns.
        let before = spawn_log::spawns_in(&repo).len();
        let pkg = read_proposal_by_ref(&repo, &multi_summary.ref_name)
            .unwrap()
            .expect("proposal must exist");
        let read_spawns = spawn_log::spawns_in(&repo).len() - before;
        assert_eq!(pkg.files.len(), 16);
        assert!(
            read_spawns <= 4,
            "read_proposal_by_ref spawned {read_spawns} Git processes (ceiling: 4)"
        );

        // 3. inspect_merge_conflicts_quarantined over 16 files: <= 3 Git spawns.
        let before = spawn_log::spawns_in(&repo).len();
        let inspection = inspect_merge_conflicts_quarantined(&repo, &tip_oid, &feat_oid).unwrap();
        let inspect_spawns = spawn_log::spawns_in(&repo).len() - before;
        assert!(!inspection.clean);
        assert_eq!(inspection.conflicts.len(), 16);
        for conflict in &inspection.conflicts {
            assert!(
                conflict.conflict_blob_bytes.is_some(),
                "missing conflict blob for {}",
                conflict.key.path
            );
        }
        assert!(
            inspect_spawns <= 3,
            "inspect_merge_conflicts_quarantined spawned {inspect_spawns} Git processes (ceiling: 3)"
        );
    }

    #[test]
    fn read_proposal_chunks_batches_when_total_bytes_exceed_48_mib_budget() {
        use crate::engine::process::spawn_log;

        let (_dir, repo) = init_test_repo();
        let (_base, tip, feat) = setup_conflict_pair(&repo);

        // 4 files x 13 MiB = 52 MiB (> 48 MiB PROPOSAL_BATCH_BYTE_BUDGET, each <= 16 MiB).
        let file_len = 13 * 1024 * 1024;
        let files: Vec<ProposedFileInput> = (0..4u8)
            .map(|i| {
                let mut bytes = vec![b'a' + i; file_len];
                bytes[0] = b'0' + i;
                bytes[file_len - 1] = b'\n';
                ProposedFileInput {
                    path: format!("large_{i}.txt"),
                    mode: "100644".to_string(),
                    bytes,
                }
            })
            .collect();

        let summary = create_proposal(
            &repo,
            &CreateProposalRequest {
                branch: "main".to_string(),
                tip_oid: tip,
                source_commit_oid: feat,
                resolver: "chunk-test".to_string(),
                requested_by: "tester".to_string(),
                files,
                expected_old_oid: None,
            },
        )
        .unwrap();

        let before = spawn_log::spawns_in(&repo).len();
        let pkg = read_proposal_by_ref(&repo, &summary.ref_name)
            .unwrap()
            .expect("large proposal must be readable");
        let spawns = spawn_log::spawns_in(&repo).len() - before;

        assert_eq!(pkg.files.len(), 4);
        for (i, entry) in pkg.files.iter().enumerate() {
            assert_eq!(entry.path, format!("large_{i}.txt"));
            assert_eq!(entry.bytes.len(), file_len);
            assert_eq!(entry.bytes[0], b'0' + i as u8);
            assert_eq!(entry.bytes[file_len - 1], b'\n');
        }
        // 1 for-each-ref + 1 cat-file commit + 1 ls-tree -r -l -z + 2 cat-file --batch chunks = 5.
        assert_eq!(
            spawns, 5,
            "52 MiB proposal should chunk into 2 cat-file --batch calls (5 total spawns), got {spawns}"
        );
    }

    #[test]
    fn sweep_all_previews_and_prunes_across_multiple_branch_hashes_with_cas_safety() {
        let git = |repo: &Path, args: &[&str]| -> String {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(repo)
                .output_locked()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };

        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        git(repo, &["init", "-b", "main"]);
        git(repo, &["config", "user.name", "Test"]);
        git(repo, &["config", "user.email", "test@example.com"]);
        std::fs::write(repo.join("a.txt"), "base\n").unwrap();
        git(repo, &["add", "a.txt"]);
        git(repo, &["commit", "-m", "init"]);
        let base_oid = git(repo, &["rev-parse", "HEAD"]);

        let make_commit = |msg: &str, ts: i64| -> String {
            let tree = git(repo, &["rev-parse", "HEAD^{tree}"]);
            let date = format!("{ts} +0000");
            let out = std::process::Command::new("git")
                .args(["commit-tree", &tree, "-p", &base_oid, "-m", msg])
                .env("GIT_AUTHOR_DATE", &date)
                .env("GIT_COMMITTER_DATE", &date)
                .current_dir(repo)
                .output_locked()
                .unwrap();
            assert!(out.status.success());
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };

        let now = 1_750_000_000i64;
        let old_ts = now - (10 * 86_400);
        let fresh_ts_1 = now - 3_600;
        let fresh_ts_2 = now - 1_800;
        let fresh_ts_3 = now - 600;

        // Branch A: 1 expired + 3 fresh (cap 2 -> 1 excess)
        let a_exp = make_commit("a-exp", old_ts);
        let a_f1 = make_commit("a-f1", fresh_ts_1);
        let a_f2 = make_commit("a-f2", fresh_ts_2);
        let a_f3 = make_commit("a-f3", fresh_ts_3);
        let a_exp_ref = proposal_ref_name("main", &a_exp).unwrap();
        let a_f1_ref = proposal_ref_name("main", &a_f1).unwrap();
        let a_f2_ref = proposal_ref_name("main", &a_f2).unwrap();
        let a_f3_ref = proposal_ref_name("main", &a_f3).unwrap();
        for (r, oid) in [
            (&a_exp_ref, &a_exp),
            (&a_f1_ref, &a_f1),
            (&a_f2_ref, &a_f2),
            (&a_f3_ref, &a_f3),
        ] {
            git(repo, &["update-ref", r, oid]);
        }

        // Branch B: 1 expired + 1 fresh (both under cap)
        let b_exp = make_commit("b-exp", old_ts);
        let b_f1 = make_commit("b-f1", fresh_ts_2);
        let b_exp_ref = proposal_ref_name("release", &b_exp).unwrap();
        let b_f1_ref = proposal_ref_name("release", &b_f1).unwrap();
        git(repo, &["update-ref", &b_exp_ref, &b_exp]);
        git(repo, &["update-ref", &b_f1_ref, &b_f1]);

        // Unrelated sibling refs must never be touched.
        git(repo, &["update-ref", "refs/gitpulse/ops/keep-1", &base_oid]);
        git(
            repo,
            &["update-ref", "refs/gitpulse/turns/keep-1", &base_oid],
        );
        git(repo, &["tag", "v1.0.0"]);

        let sweeper =
            ProposalSweeper::new(Duration::from_secs(7 * 86_400), 2, PROPOSAL_SWEEP_TIMEOUT);

        // 1. Dry-run preview reports exact counts without deleting anything.
        let preview = sweeper.sweep_all_at(repo, now, true).unwrap();
        assert_eq!(preview.deleted_expired, 2);
        assert_eq!(preview.deleted_excess, 1);
        assert_eq!(preview.kept, 3);
        assert_eq!(preview.total_reclaimable(), 3);
        assert!(read_exact_proposal_ref(repo, &a_exp_ref).unwrap().is_some());
        assert!(read_exact_proposal_ref(repo, &b_exp_ref).unwrap().is_some());
        assert!(read_exact_proposal_ref(repo, &a_f1_ref).unwrap().is_some());

        // 2. Real sweep with concurrent CAS overwrite on `b_exp_ref` preserves it.
        let replacement = make_commit("replacement", now - 10);
        let report = sweeper
            .sweep_all_with_hook(repo, now, false, None, None, |ref_name, _| {
                if ref_name == b_exp_ref {
                    git(repo, &["update-ref", &b_exp_ref, &replacement]);
                }
            })
            .unwrap();
        assert_eq!(report.deleted_expired, 1);
        assert_eq!(report.cas_conflicts, 1);
        assert_eq!(report.deleted_excess, 1);
        assert_eq!(report.kept, 3);

        assert!(read_exact_proposal_ref(repo, &a_exp_ref).unwrap().is_none());
        assert!(read_exact_proposal_ref(repo, &a_f1_ref).unwrap().is_none());
        assert!(read_exact_proposal_ref(repo, &a_f2_ref).unwrap().is_some());
        assert!(read_exact_proposal_ref(repo, &a_f3_ref).unwrap().is_some());
        assert_eq!(
            read_exact_proposal_ref(repo, &b_exp_ref)
                .unwrap()
                .unwrap()
                .0,
            replacement
        );
        assert!(read_exact_proposal_ref(repo, &b_f1_ref).unwrap().is_some());

        // Sibling internal refs, branch, and tag remain untouched.
        assert_eq!(git(repo, &["rev-parse", "refs/heads/main"]), base_oid);
        assert_eq!(git(repo, &["rev-parse", "refs/tags/v1.0.0"]), base_oid);
        assert_eq!(
            git(repo, &["rev-parse", "refs/gitpulse/ops/keep-1"]),
            base_oid
        );
        assert_eq!(
            git(repo, &["rev-parse", "refs/gitpulse/turns/keep-1"]),
            base_oid
        );
    }
}
