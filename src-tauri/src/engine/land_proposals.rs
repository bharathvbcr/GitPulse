// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
    resolve_git_common_dir, without_lazy_fetch,
};
use crate::engine::git_writer::{
    absent_oid_for_len, is_full_oid, validate_ref_name, SNAPSHOT_IDENTITY_ARGS,
};
use crate::engine::land_queue::{ScratchVerificationPolicy, ScratchVerifyOutcome};
use crate::engine::object_quarantine::ObjectQuarantine;
use crate::engine::process::{DEFAULT_TIMEOUT, MAX_OUTPUT_BYTES};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsStr;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};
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
/// Deterministic resolver identifier recorded in the `Resolver:` commit trailer
/// when one or more conflicted files are pre-resolved mechanically.
pub const MECHANICAL_RESOLVER_ID: &str = "mechanical-pre-resolver";

const BRANCH_HASH_HEX_LEN: usize = 16;
const MAX_TRAILER_BYTES: usize = 1024;
const MAX_STDERR_BYTES: usize = 64 * 1024;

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

    pub(crate) fn is_resolved_by_rule(&self) -> bool {
        self.outcome == FileResolutionOutcome::Resolved
            && self.origin == ResolutionOrigin::Rule
            && self.hold_reason.is_none()
            && self.resolved_bytes.is_some()
    }
}

/// Scoped key for cached tree-OID verification outcomes.
///
/// Keying by `(tree_oid, policy, runner_fingerprint)` guarantees that a
/// verification recorded under one policy or runner configuration cannot be
/// reused after `.waylode/ci.toml`, CI manifests, or branch verification
/// policy changes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct VerifiedTreeKey {
    pub tree_oid: String,
    pub policy: ScratchVerificationPolicy,
    pub runner_fingerprint: String,
}

impl VerifiedTreeKey {
    pub fn new(
        tree_oid: impl Into<String>,
        policy: ScratchVerificationPolicy,
        runner_fingerprint: impl Into<String>,
    ) -> Self {
        Self {
            tree_oid: tree_oid.into(),
            policy,
            runner_fingerprint: runner_fingerprint.into(),
        }
    }
}

/// Thread-safe handle to the scoped `(tree_oid, policy, runner_fingerprint)`
/// verification cache shared across parallel scratch verifiers and speculative
/// lookahead workers.
#[derive(Debug, Default, Clone)]
pub struct ScopedTreeVerificationCache {
    inner: Arc<RwLock<HashMap<VerifiedTreeKey, ScratchVerifyOutcome>>>,
}

impl ScopedTreeVerificationCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records that `tree_oid` (exact Git tree object ID, never a commit SHA)
    /// passed verification with `outcome` under `(policy, runner_fingerprint)`.
    ///
    /// Fails closed if `tree_oid` is not a full lowercase OID, if
    /// `runner_fingerprint` is empty, or if `outcome` does not satisfy
    /// `policy` (e.g. `NarrowedPassed` under `RequireFullSuite`).
    pub fn insert(
        &self,
        tree_oid: &str,
        policy: ScratchVerificationPolicy,
        runner_fingerprint: &str,
        outcome: ScratchVerifyOutcome,
    ) -> Result<(), CommandError> {
        if !is_full_lowercase_oid(tree_oid) {
            return Err(format!("Invalid tree OID for verification cache: {tree_oid:?}").into());
        }
        if runner_fingerprint.trim().is_empty() {
            return Err("Empty runner fingerprint for verification cache".into());
        }
        if !outcome.satisfies(policy) {
            return Err(format!(
                "Verification outcome {outcome:?} does not satisfy policy {}",
                policy.as_str()
            )
            .into());
        }
        let key = VerifiedTreeKey {
            tree_oid: tree_oid.to_string(),
            policy,
            runner_fingerprint: runner_fingerprint.to_string(),
        };
        let mut map = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Never downgrade a recorded FullSuitePassed to NarrowedPassed for the same key.
        if matches!(map.get(&key), Some(ScratchVerifyOutcome::FullSuitePassed)) {
            return Ok(());
        }
        map.insert(key, outcome);
        Ok(())
    }

    /// Looks up the cached [`ScratchVerifyOutcome`] for
    /// `(tree_oid, policy, runner_fingerprint)`.
    ///
    /// Returns `None` on invalid OID, empty fingerprint, cache miss, or if the
    /// stored outcome does not satisfy `policy`.
    pub fn get(
        &self,
        tree_oid: &str,
        policy: ScratchVerificationPolicy,
        runner_fingerprint: &str,
    ) -> Option<ScratchVerifyOutcome> {
        if !is_full_lowercase_oid(tree_oid) || runner_fingerprint.trim().is_empty() {
            return None;
        }
        let key = VerifiedTreeKey {
            tree_oid: tree_oid.to_string(),
            policy,
            runner_fingerprint: runner_fingerprint.to_string(),
        };
        let map = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.get(&key)
            .copied()
            .filter(|outcome| outcome.satisfies(policy))
    }

    /// Returns `true` iff `(tree_oid, policy, runner_fingerprint)` has an active
    /// cached verification outcome that satisfies `policy`.
    pub fn is_verified(
        &self,
        tree_oid: &str,
        policy: ScratchVerificationPolicy,
        runner_fingerprint: &str,
    ) -> bool {
        self.get(tree_oid, policy, runner_fingerprint).is_some()
    }

    pub fn len(&self) -> usize {
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Reusable conflict resolution and tree-OID verification cache across tip moves.
#[derive(Debug, Default, Clone)]
pub struct ConflictVerdictCache {
    verdicts: HashMap<ConflictFileKey, FileResolutionVerdict>,
    current_keys: HashSet<ConflictFileKey>,
    scoped_verified_trees: ScopedTreeVerificationCache,
}

impl ConflictVerdictCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns a cheaply clonable thread-safe handle to the scoped tree-OID
    /// verification cache for concurrent scratch verifiers and speculative
    /// lookahead workers.
    pub fn scoped_tree_cache(&self) -> ScopedTreeVerificationCache {
        self.scoped_verified_trees.clone()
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
    /// passed verification with `outcome` under `(policy, runner_fingerprint)`.
    ///
    /// Fails closed if `tree_oid` is not a full lowercase OID, if
    /// `runner_fingerprint` is empty, or if `outcome` does not satisfy
    /// `policy` (e.g. `NarrowedPassed` under `RequireFullSuite`).
    pub fn mark_verified_tree(
        &mut self,
        tree_oid: &str,
        policy: ScratchVerificationPolicy,
        runner_fingerprint: &str,
        outcome: ScratchVerifyOutcome,
    ) -> Result<(), CommandError> {
        self.scoped_verified_trees
            .insert(tree_oid, policy, runner_fingerprint, outcome)
    }

    /// Looks up the cached [`ScratchVerifyOutcome`] for
    /// `(tree_oid, policy, runner_fingerprint)`.
    ///
    /// Returns `None` on invalid OID, empty fingerprint, cache miss, or if the
    /// stored outcome does not satisfy `policy`.
    pub fn verified_tree_outcome(
        &self,
        tree_oid: &str,
        policy: ScratchVerificationPolicy,
        runner_fingerprint: &str,
    ) -> Option<ScratchVerifyOutcome> {
        self.scoped_verified_trees
            .get(tree_oid, policy, runner_fingerprint)
    }

    /// Returns `true` iff `(tree_oid, policy, runner_fingerprint)` has an active
    /// cached verification outcome that satisfies `policy`.
    pub fn is_tree_verified(
        &self,
        tree_oid: &str,
        policy: ScratchVerificationPolicy,
        runner_fingerprint: &str,
    ) -> bool {
        self.scoped_verified_trees
            .is_verified(tree_oid, policy, runner_fingerprint)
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
    if let Ok(Some(gix_repo)) = crate::engine::gix_pool::open_repo(repo, "gix proposal ref") {
        if matches!(gix_repo.try_find_reference(ref_name), Ok(None)) {
            return Ok(None);
        }
    }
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

fn parse_proposal_commit(
    repo: &Path,
    ref_name: &str,
    proposal_commit_oid: &str,
    committer_unix: i64,
) -> Result<ProposalSummary, CommandError> {
    let raw = git_text(repo, &["cat-file", "commit", proposal_commit_oid])?;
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

    let ls_run = git_captured(repo, &["ls-tree", "-r", "-z", &summary.tree_oid])?
        .require_complete("git ls-tree")?;
    if !ls_run.success {
        return Err(format!(
            "Failed reading proposal tree {}: {}",
            summary.tree_oid,
            String::from_utf8_lossy(&ls_run.stderr).trim()
        )
        .into());
    }

    let mut files = Vec::new();
    for record in ls_run.stdout.split(|&b| b == 0).filter(|r| !r.is_empty()) {
        if files.len() >= MAX_PROPOSAL_FILES {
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
        if obj_type != "blob" || !is_full_lowercase_oid(blob_oid) {
            return Err(format!(
                "Invalid proposal tree entry for {path:?}: type={obj_type:?}, oid={blob_oid:?}"
            )
            .into());
        }
        validate_proposed_path(path)?;
        let size_text = git_text(repo, &["cat-file", "-s", blob_oid])?;
        let size: usize = size_text
            .trim()
            .parse()
            .map_err(|_| format!("Invalid blob size for {blob_oid}"))?;
        if size > MAX_PROPOSAL_FILE_BYTES {
            return Err(format!(
                "Proposal blob {blob_oid} ({path}) exceeds {MAX_PROPOSAL_FILE_BYTES} bytes"
            )
            .into());
        }
        let bytes = crate::engine::git_cli::git(repo, &["cat-file", "blob", blob_oid])?;
        files.push(ProposedFileEntry {
            path: path.to_string(),
            mode: mode.to_string(),
            blob_oid: blob_oid.to_string(),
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

    let mut proposals = Vec::new();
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
        match parse_proposal_commit(repo, ref_name, oid, committer_unix) {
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
    if !is_full_oid(ours_commit) || !is_full_oid(theirs_commit) {
        return Err("Merge operands must be full commit OIDs".into());
    }
    let quarantine = ObjectQuarantine::new(repo).map_err(|e| CommandError::plain(e.to_string()))?;
    let alternates = quarantine_alternates(repo)?;
    inspect_merge_conflicts_in_quarantine(
        repo,
        &quarantine,
        &alternates,
        ours_commit,
        theirs_commit,
    )
}

/// Inspects a 3-way merge `(ours_commit, theirs_commit)` inside an existing
/// [`ObjectQuarantine`], allowing inspection of commits already materialized in
/// the same quarantine session without mutating the main ODB, index, or
/// working tree.
pub(crate) fn inspect_merge_conflicts_in_quarantine(
    repo: &Path,
    quarantine: &ObjectQuarantine,
    alternates: &OsStr,
    ours_commit: &str,
    theirs_commit: &str,
) -> Result<QuarantinedMergeInspection, CommandError> {
    if !is_full_oid(ours_commit) || !is_full_oid(theirs_commit) {
        return Err("Merge operands must be full commit OIDs".into());
    }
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
            read_blob_from_quarantined_tree(repo, quarantine, alternates, &merged_tree_oid, &path)?;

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

/// Reads a single blob by OID inside `quarantine` (reading through `alternates`),
/// bounded by [`MAX_PROPOSAL_FILE_BYTES`].
pub(crate) fn read_blob_from_quarantine(
    repo: &Path,
    quarantine: &ObjectQuarantine,
    alternates: &OsStr,
    oid: &str,
) -> Result<Option<Vec<u8>>, CommandError> {
    if oid.is_empty() {
        return Ok(None);
    }
    if !is_full_lowercase_oid(oid) {
        return Err(format!("Invalid blob OID {oid:?}").into());
    }
    let bytes = run_quarantined_with_stdin(
        repo,
        quarantine,
        alternates,
        &["cat-file", "blob", oid],
        b"",
        DEFAULT_TIMEOUT,
    )?;
    if bytes.len() > MAX_PROPOSAL_FILE_BYTES {
        return Ok(None);
    }
    Ok(Some(bytes))
}

/// Materializes a resolved candidate tree inside `quarantine` by replacing the
/// specified conflicted paths in `base_merged_tree_oid` with their resolved
/// blobs, without touching the repository's `.git/index` or working tree.
pub(crate) fn materialize_resolved_tree_in_quarantine(
    repo: &Path,
    quarantine: &ObjectQuarantine,
    alternates: &OsStr,
    base_merged_tree_oid: &str,
    resolved_files: &[ProposedFileInput],
) -> Result<String, CommandError> {
    if !is_full_lowercase_oid(base_merged_tree_oid) {
        return Err(format!("Invalid base merged tree OID: {base_merged_tree_oid:?}").into());
    }
    if resolved_files.is_empty() {
        return Ok(base_merged_tree_oid.to_string());
    }

    #[derive(Default)]
    struct TreePatch {
        files: BTreeMap<String, (String, String)>,
        dirs: BTreeMap<String, TreePatch>,
    }

    fn insert_patch(
        node: &mut TreePatch,
        segments: &[&str],
        mode: String,
        blob_oid: String,
        full_path: &str,
    ) -> Result<(), CommandError> {
        let Some((head, tail)) = segments.split_first() else {
            return Err(format!("Empty path segments for {full_path:?}").into());
        };
        if tail.is_empty() {
            if node.dirs.contains_key(*head) || node.files.contains_key(*head) {
                return Err(format!("Duplicate or colliding resolved path: {full_path:?}").into());
            }
            node.files.insert((*head).to_string(), (mode, blob_oid));
            Ok(())
        } else {
            if node.files.contains_key(*head) {
                return Err(
                    format!("File/directory collision in resolved path: {full_path:?}").into(),
                );
            }
            let child = node.dirs.entry((*head).to_string()).or_default();
            insert_patch(child, tail, mode, blob_oid, full_path)
        }
    }

    fn apply_patch(
        repo: &Path,
        quarantine: &ObjectQuarantine,
        alternates: &OsStr,
        base_tree_oid: Option<&str>,
        patch: &TreePatch,
    ) -> Result<String, CommandError> {
        // Parse existing entries in `base_tree_oid` (if present).
        // Map: name -> (mode, obj_type, oid)
        let mut entries: BTreeMap<String, (String, String, String)> = BTreeMap::new();
        if let Some(tree_oid) = base_tree_oid {
            let deadline = Instant::now() + DEFAULT_TIMEOUT;
            let ls = quarantine
                .run(repo, &["ls-tree", "-z", tree_oid], deadline)
                .map_err(|e| CommandError::plain(e.to_string()))?;
            if !ls.success {
                return Err(format!(
                    "ls-tree failed for {tree_oid}: {}",
                    String::from_utf8_lossy(&ls.stderr).trim()
                )
                .into());
            }
            for record in ls.stdout.split(|&b| b == 0) {
                if record.is_empty() {
                    continue;
                }
                let Some(tab) = record.iter().position(|&b| b == b'\t') else {
                    return Err("Malformed ls-tree record while materializing resolved tree".into());
                };
                let meta = std::str::from_utf8(&record[..tab])
                    .map_err(|e| format!("Invalid UTF-8 in ls-tree header: {e}"))?;
                let name = std::str::from_utf8(&record[tab + 1..])
                    .map_err(|e| format!("Invalid UTF-8 in ls-tree name: {e}"))?;
                let mut parts = meta.split_whitespace();
                let mode = parts.next().unwrap_or_default().to_string();
                let obj_type = parts.next().unwrap_or_default().to_string();
                let oid = parts.next().unwrap_or_default().to_string();
                if mode.is_empty() || obj_type.is_empty() || !is_full_lowercase_oid(&oid) {
                    return Err(format!("Invalid ls-tree entry: {meta}").into());
                }
                entries.insert(name.to_string(), (mode, obj_type, oid));
            }
        }

        for (name, (mode, blob_oid)) in &patch.files {
            entries.insert(
                name.clone(),
                (mode.clone(), "blob".to_string(), blob_oid.clone()),
            );
        }

        for (dir_name, sub_patch) in &patch.dirs {
            let existing_subtree_oid = entries
                .get(dir_name)
                .filter(|(_, obj_type, _)| obj_type == "tree")
                .map(|(_, _, oid)| oid.as_str());
            let new_subtree_oid = apply_patch(
                repo,
                quarantine,
                alternates,
                existing_subtree_oid,
                sub_patch,
            )?;
            entries.insert(
                dir_name.clone(),
                ("040000".to_string(), "tree".to_string(), new_subtree_oid),
            );
        }

        let mut mktree_input = Vec::new();
        for (name, (mode, obj_type, oid)) in &entries {
            mktree_input.extend_from_slice(format!("{mode} {obj_type} {oid}\t{name}\0").as_bytes());
        }
        let out = run_quarantined_with_stdin(
            repo,
            quarantine,
            alternates,
            &["mktree", "-z"],
            &mktree_input,
            DEFAULT_TIMEOUT,
        )?;
        let new_tree_oid = String::from_utf8_lossy(&out).trim().to_string();
        if !is_full_lowercase_oid(&new_tree_oid) {
            return Err(format!("mktree returned invalid tree OID: {new_tree_oid:?}").into());
        }
        Ok(new_tree_oid)
    }

    let mut root_patch = TreePatch::default();
    for file in resolved_files {
        if !matches!(file.mode.as_str(), "100644" | "100755" | "120000") {
            return Err(format!("Invalid Git mode {:?} for {}", file.mode, file.path).into());
        }
        if file.bytes.len() > MAX_PROPOSAL_FILE_BYTES {
            return Err(format!(
                "Resolved blob for {} exceeds {MAX_PROPOSAL_FILE_BYTES} bytes",
                file.path
            )
            .into());
        }
        let segments = validate_proposed_path(&file.path)?;
        let out = run_quarantined_with_stdin(
            repo,
            quarantine,
            alternates,
            &["hash-object", "-w", "--stdin"],
            &file.bytes,
            DEFAULT_TIMEOUT,
        )?;
        let blob_oid = String::from_utf8_lossy(&out).trim().to_string();
        if !is_full_lowercase_oid(&blob_oid) {
            return Err(format!("hash-object returned invalid blob OID: {blob_oid:?}").into());
        }
        insert_patch(
            &mut root_patch,
            &segments,
            file.mode.clone(),
            blob_oid,
            &file.path,
        )?;
    }

    apply_patch(
        repo,
        quarantine,
        alternates,
        Some(base_merged_tree_oid),
        &root_patch,
    )
}

fn read_blob_from_quarantined_tree(
    repo: &Path,
    quarantine: &ObjectQuarantine,
    alternates: &OsStr,
    tree_oid: &str,
    rel_path: &str,
) -> Result<(Option<String>, Option<Vec<u8>>), CommandError> {
    let deadline = Instant::now() + DEFAULT_TIMEOUT;
    let literal = format!(":(literal){rel_path}");
    let ls = quarantine
        .run(repo, &["ls-tree", "-z", tree_oid, "--", &literal], deadline)
        .map_err(|e| CommandError::plain(e.to_string()))?;
    if !ls.success {
        return Err(format!(
            "Failed reading merged tree entry for {rel_path}: {}",
            String::from_utf8_lossy(&ls.stderr).trim()
        )
        .into());
    }
    let Some(record) = ls.stdout.split(|&b| b == 0).find(|r| !r.is_empty()) else {
        return Ok((None, None));
    };
    let Some(tab) = record.iter().position(|&b| b == b'\t') else {
        return Err("Malformed ls-tree output for merged tree".into());
    };
    let meta = std::str::from_utf8(&record[..tab])
        .map_err(|e| format!("Invalid UTF-8 in ls-tree header: {e}"))?;
    let mut parts = meta.split_whitespace();
    let mode = parts.next().unwrap_or_default().to_string();
    let obj_type = parts.next().unwrap_or_default();
    let oid = parts.next().unwrap_or_default();
    if obj_type != "blob" || !is_full_lowercase_oid(oid) {
        return Ok((Some(mode), None));
    }
    let bytes = run_quarantined_with_stdin(
        repo,
        quarantine,
        alternates,
        &["cat-file", "blob", oid],
        b"",
        DEFAULT_TIMEOUT,
    )?;
    if bytes.len() > MAX_PROPOSAL_FILE_BYTES {
        return Err(format!(
            "Merged conflict blob for {rel_path} exceeds {MAX_PROPOSAL_FILE_BYTES} bytes"
        )
        .into());
    }
    Ok((Some(mode), Some(bytes)))
}

/// Extracts [`ConflictFileKey`] entries for `(ours_commit, theirs_commit)` in a
/// quarantined `merge-tree` without mutating the repository or working tree.
pub fn extract_conflict_keys(
    repo: &Path,
    ours_commit: &str,
    theirs_commit: &str,
) -> Result<Vec<ConflictFileKey>, CommandError> {
    let inspection = inspect_merge_conflicts_quarantined(repo, ours_commit, theirs_commit)?;
    Ok(inspection.conflicts.into_iter().map(|c| c.key).collect())
}

// ── Deterministic Mechanical Pre-Resolver ────────────────────────────────────

/// Deterministic, fail-closed mechanical pre-resolver for routine conflict classes
/// (additive import blocks and supported lockfiles).
///
/// Uses only local Git stage blobs and deterministic parsers. Never mutates the
/// working tree or `.git/index`, never invokes external models or network calls,
/// and validates every resolved buffer with [`ConflictResolver::validate_marker_free`].
pub(crate) mod mechanical_resolver {
    use super::{
        git_captured, is_full_lowercase_oid, without_lazy_fetch, ExtractedConflictFile,
        MAX_PROPOSAL_FILE_BYTES,
    };
    use crate::diff::conflict::ConflictResolver;
    use crate::diff::conflict_session::conflict_marker_size;
    use serde_json::{Map as JsonMap, Value as JsonValue};
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::Path;

    /// Validated marker-free output from the deterministic mechanical pre-resolver.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) struct MechanicalResolution {
        pub mode: String,
        pub bytes: Vec<u8>,
        pub rule: &'static str,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum LineEnding {
        Lf,
        Crlf,
    }

    impl LineEnding {
        fn as_str(self) -> &'static str {
            match self {
                Self::Lf => "\n",
                Self::Crlf => "\r\n",
            }
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum ImportLang {
        JsTs,
        Rust,
        Python,
        Go,
    }

    /// Attempts to mechanically resolve a single conflicted file from its 3-way
    /// Git stage blobs `(base, ours, theirs)`.
    ///
    /// Returns `None` (fail-closed) for symlinks, mode mismatches, missing stages,
    /// binary or oversized files, parse ambiguity, edits outside supported rules,
    /// or if the output fails [`ConflictResolver::validate_marker_free`].
    pub(crate) fn try_resolve_mechanical_conflict(
        repo: &Path,
        conflict: &ExtractedConflictFile,
    ) -> Option<MechanicalResolution> {
        let key = &conflict.key;

        // Require identical regular-file modes across all 3 stages (rejects symlinks 120000,
        // submodules 160000, mode conflicts, and add/delete or add/add missing stages).
        if !matches!(key.ours_mode.as_str(), "100644" | "100755")
            || key.base_mode != key.ours_mode
            || key.theirs_mode != key.ours_mode
        {
            return None;
        }
        if !is_full_lowercase_oid(&key.base_oid)
            || !is_full_lowercase_oid(&key.ours_oid)
            || !is_full_lowercase_oid(&key.theirs_oid)
        {
            return None;
        }

        // Fast-path skip for files that cannot match any mechanical rule.
        if !is_candidate_path(&key.path) {
            return None;
        }

        let base = read_stage_blob(repo, &key.base_oid)?;
        let ours = read_stage_blob(repo, &key.ours_oid)?;
        let theirs = read_stage_blob(repo, &key.theirs_oid)?;

        let (rule, bytes) = resolve_mechanical_stages(&key.path, &base, &ours, &theirs)?;
        validate_resolved_bytes(repo, &key.path, &bytes)?;

        Some(MechanicalResolution {
            mode: key.ours_mode.clone(),
            bytes,
            rule,
        })
    }

    /// Validates that a candidate resolved byte buffer is within size limits,
    /// non-binary UTF-8, and free of conflict markers for the repository's
    /// configured `conflict-marker-size`.
    pub(crate) fn validate_resolved_bytes(repo: &Path, path: &str, bytes: &[u8]) -> Option<()> {
        if bytes.len() > MAX_PROPOSAL_FILE_BYTES || bytes.contains(&0) {
            return None;
        }
        let text = std::str::from_utf8(bytes).ok()?;
        let marker_size = conflict_marker_size(repo, path).unwrap_or(7);
        ConflictResolver::validate_marker_free(text, marker_size).ok()?;
        Some(())
    }

    fn read_stage_blob(repo: &Path, oid: &str) -> Option<Vec<u8>> {
        let run = without_lazy_fetch(|| git_captured(repo, &["cat-file", "blob", oid]))
            .ok()?
            .require_complete("git cat-file blob")
            .ok()?;
        if !run.success || run.stdout.len() > MAX_PROPOSAL_FILE_BYTES || run.stdout.contains(&0) {
            return None;
        }
        Some(run.stdout)
    }

    fn is_candidate_path(path: &str) -> bool {
        is_package_lock_path(path)
            || is_cargo_lock_path(path)
            || import_lang_for_path(path).is_some()
    }

    fn is_package_lock_path(path: &str) -> bool {
        matches!(
            Path::new(path).file_name().and_then(|n| n.to_str()),
            Some("package-lock.json" | "npm-shrinkwrap.json")
        )
    }

    fn is_cargo_lock_path(path: &str) -> bool {
        matches!(
            Path::new(path).file_name().and_then(|n| n.to_str()),
            Some("Cargo.lock")
        )
    }

    fn import_lang_for_path(path: &str) -> Option<ImportLang> {
        let ext = Path::new(path).extension()?.to_str()?;
        match ext.to_ascii_lowercase().as_str() {
            "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs" => Some(ImportLang::JsTs),
            "rs" => Some(ImportLang::Rust),
            "py" | "pyi" => Some(ImportLang::Python),
            "go" => Some(ImportLang::Go),
            _ => None,
        }
    }

    /// Pure deterministic 3-way mechanical resolver operating on stage byte slices.
    pub(crate) fn resolve_mechanical_stages(
        path: &str,
        base: &[u8],
        ours: &[u8],
        theirs: &[u8],
    ) -> Option<(&'static str, Vec<u8>)> {
        if base.len() > MAX_PROPOSAL_FILE_BYTES
            || ours.len() > MAX_PROPOSAL_FILE_BYTES
            || theirs.len() > MAX_PROPOSAL_FILE_BYTES
        {
            return None;
        }
        if base.contains(&0) || ours.contains(&0) || theirs.contains(&0) {
            return None;
        }
        let base_str = std::str::from_utf8(base).ok()?;
        let ours_str = std::str::from_utf8(ours).ok()?;
        let theirs_str = std::str::from_utf8(theirs).ok()?;

        let eol = detect_consistent_eol(base_str, ours_str, theirs_str)?;

        let result = if is_package_lock_path(path) {
            resolve_package_lock_json(base_str, ours_str, theirs_str, eol)
                .map(|bytes| ("lockfile:package-lock.json", bytes))
        } else if is_cargo_lock_path(path) {
            resolve_cargo_lock(base_str, ours_str, theirs_str, eol)
                .map(|bytes| ("lockfile:Cargo.lock", bytes))
        } else if let Some(lang) = import_lang_for_path(path) {
            resolve_import_block(lang, base_str, ours_str, theirs_str, eol)
                .map(|bytes| ("imports", bytes))
        } else {
            None
        }?;

        if result.1.len() > MAX_PROPOSAL_FILE_BYTES || result.1.contains(&0) {
            return None;
        }
        Some(result)
    }

    fn detect_single_eol(s: &str) -> Option<Option<LineEnding>> {
        let mut saw_lf = false;
        let mut saw_crlf = false;
        let bytes = s.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'\r' => {
                    if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                        saw_crlf = true;
                        i += 2;
                        continue;
                    }
                    // Bare CR is ambiguous; fail closed.
                    return None;
                }
                b'\n' => {
                    saw_lf = true;
                }
                _ => {}
            }
            i += 1;
        }
        if saw_lf && saw_crlf {
            return None;
        }
        if saw_crlf {
            Some(Some(LineEnding::Crlf))
        } else if saw_lf {
            Some(Some(LineEnding::Lf))
        } else {
            Some(None)
        }
    }

    fn detect_consistent_eol(base: &str, ours: &str, theirs: &str) -> Option<LineEnding> {
        let mut chosen: Option<LineEnding> = None;
        for s in [base, ours, theirs] {
            if let Some(eol) = detect_single_eol(s)? {
                if let Some(prev) = chosen {
                    if prev != eol {
                        return None;
                    }
                } else {
                    chosen = Some(eol);
                }
            }
        }
        Some(chosen.unwrap_or(LineEnding::Lf))
    }

    fn split_lines_normalized(s: &str) -> (Vec<&str>, bool) {
        let trailing_newline = s.ends_with('\n');
        let trimmed = s
            .strip_suffix("\r\n")
            .or_else(|| s.strip_suffix('\n'))
            .unwrap_or(s);
        if trimmed.is_empty() && !trailing_newline {
            return (Vec::new(), false);
        }
        let lines = trimmed
            .split('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line))
            .collect();
        (lines, trailing_newline)
    }

    // ── Import Block Rule ────────────────────────────────────────────────────

    fn resolve_import_block(
        lang: ImportLang,
        base: &str,
        ours: &str,
        theirs: &str,
        eol: LineEnding,
    ) -> Option<Vec<u8>> {
        let (base_lines, base_trailing) = split_lines_normalized(base);
        let (ours_lines, ours_trailing) = split_lines_normalized(ours);
        let (theirs_lines, theirs_trailing) = split_lines_normalized(theirs);

        // Compute longest common prefix across all three stages.
        let min_len = base_lines
            .len()
            .min(ours_lines.len())
            .min(theirs_lines.len());
        let mut prefix_len = 0;
        while prefix_len < min_len
            && base_lines[prefix_len] == ours_lines[prefix_len]
            && base_lines[prefix_len] == theirs_lines[prefix_len]
        {
            prefix_len += 1;
        }

        // Compute longest common suffix across all three stages without overlapping prefix.
        let max_suffix = (base_lines.len() - prefix_len)
            .min(ours_lines.len() - prefix_len)
            .min(theirs_lines.len() - prefix_len);
        let mut suffix_len = 0;
        while suffix_len < max_suffix
            && base_lines[base_lines.len() - 1 - suffix_len]
                == ours_lines[ours_lines.len() - 1 - suffix_len]
            && base_lines[base_lines.len() - 1 - suffix_len]
                == theirs_lines[theirs_lines.len() - 1 - suffix_len]
        {
            suffix_len += 1;
        }

        let base_mid = &base_lines[prefix_len..base_lines.len() - suffix_len];
        let ours_mid = &ours_lines[prefix_len..ours_lines.len() - suffix_len];
        let theirs_mid = &theirs_lines[prefix_len..theirs_lines.len() - suffix_len];

        // Require a genuine two-sided change.
        if ours_mid == base_mid || theirs_mid == base_mid {
            return None;
        }

        // Determine whether this is a Go parenthesized `import (...)` block context.
        let in_go_block = lang == ImportLang::Go
            && is_inside_go_import_block(
                &base_lines[..prefix_len],
                &base_lines[base_lines.len() - suffix_len..],
            );

        // Every line in the changed region across all three stages must be a valid
        // single-line sortable import statement. Any edit outside imports fails closed.
        let is_valid = |line: &str| is_sortable_import_line(lang, line, in_go_block);
        if !base_mid.iter().all(|l| is_valid(l))
            || !ours_mid.iter().all(|l| is_valid(l))
            || !theirs_mid.iter().all(|l| is_valid(l))
        {
            return None;
        }

        // Require consistent leading indentation across the changed import lines.
        let sample_line = ours_mid.first().or_else(|| theirs_mid.first())?;
        let indent = leading_whitespace(sample_line);
        if !base_mid.iter().all(|l| leading_whitespace(l) == indent)
            || !ours_mid.iter().all(|l| leading_whitespace(l) == indent)
            || !theirs_mid.iter().all(|l| leading_whitespace(l) == indent)
        {
            return None;
        }

        // Strictly additive: every line present in base_mid must remain in both ours_mid
        // and theirs_mid (no deletions or in-place edits of existing imports).
        let ours_set: BTreeSet<&str> = ours_mid.iter().copied().collect();
        let theirs_set: BTreeSet<&str> = theirs_mid.iter().copied().collect();
        if !base_mid
            .iter()
            .all(|l| ours_set.contains(l) && theirs_set.contains(l))
        {
            return None;
        }

        // Expand across immediately contiguous sortable imports of matching indentation
        // so the merged import block is canonically sorted and deduplicated.
        let mut block_start = prefix_len;
        while block_start > 0 {
            let candidate = base_lines[block_start - 1];
            if is_valid(candidate) && leading_whitespace(candidate) == indent {
                block_start -= 1;
            } else {
                break;
            }
        }
        let mut block_end_from_end = suffix_len;
        while block_end_from_end > 0 {
            let candidate = base_lines[base_lines.len() - block_end_from_end];
            if is_valid(candidate) && leading_whitespace(candidate) == indent {
                block_end_from_end -= 1;
            } else {
                break;
            }
        }

        let mut merged_imports: BTreeSet<&str> = BTreeSet::new();
        for &line in &base_lines[block_start..prefix_len] {
            merged_imports.insert(line);
        }
        for &line in ours_mid {
            merged_imports.insert(line);
        }
        for &line in theirs_mid {
            merged_imports.insert(line);
        }
        for &line in
            &base_lines[base_lines.len() - suffix_len..base_lines.len() - block_end_from_end]
        {
            merged_imports.insert(line);
        }

        let mut out_lines: Vec<&str> =
            Vec::with_capacity(block_start + merged_imports.len() + block_end_from_end);
        out_lines.extend_from_slice(&base_lines[..block_start]);
        out_lines.extend(merged_imports);
        out_lines.extend_from_slice(&base_lines[base_lines.len() - block_end_from_end..]);

        let mut output = out_lines.join(eol.as_str());
        if base_trailing || ours_trailing || theirs_trailing {
            output.push_str(eol.as_str());
        }
        Some(output.into_bytes())
    }

    fn leading_whitespace(line: &str) -> &str {
        let trimmed_len = line.trim_start_matches([' ', '\t']).len();
        &line[..line.len() - trimmed_len]
    }

    fn is_inside_go_import_block(prefix: &[&str], suffix: &[&str]) -> bool {
        let has_open = prefix.iter().rev().any(|line| {
            let t = line.trim();
            t == "import ("
        }) && !prefix
            .iter()
            .rev()
            .take_while(|line| line.trim() != "import (")
            .any(|line| line.trim() == ")");
        let has_close = suffix.iter().any(|line| line.trim() == ")");
        has_open && has_close
    }

    fn has_balanced_braces(s: &str) -> bool {
        let mut depth: i32 = 0;
        for ch in s.chars() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth < 0 {
                        return false;
                    }
                }
                _ => {}
            }
        }
        depth == 0
    }

    fn is_sortable_import_line(lang: ImportLang, line: &str, in_go_block: bool) -> bool {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return false;
        }
        match lang {
            ImportLang::JsTs => {
                // Reject comments and multi-statement lines.
                if trimmed.contains("//") || trimmed.contains("/*") || trimmed.contains("*/") {
                    return false;
                }
                if !trimmed.starts_with("import ") {
                    return false;
                }
                // Exclude bare side-effect imports (`import './polyfill';`) which are order-sensitive.
                if !trimmed.contains(" from ") {
                    return false;
                }
                if !has_balanced_braces(trimmed) {
                    return false;
                }
                let semi_count = trimmed.bytes().filter(|&b| b == b';').count();
                if semi_count > 1 || (semi_count == 1 && !trimmed.ends_with(';')) {
                    return false;
                }
                let without_semi = trimmed.strip_suffix(';').unwrap_or(trimmed).trim_end();
                without_semi.ends_with('\'') || without_semi.ends_with('"')
            }
            ImportLang::Rust => {
                if trimmed.contains("//") || trimmed.contains("/*") || trimmed.contains("*/") {
                    return false;
                }
                if !trimmed.starts_with("use ") || !trimmed.ends_with(';') {
                    return false;
                }
                let semi_count = trimmed.bytes().filter(|&b| b == b';').count();
                if semi_count != 1 {
                    return false;
                }
                has_balanced_braces(trimmed)
            }
            ImportLang::Python => {
                if trimmed.contains('#')
                    || trimmed.contains(';')
                    || trimmed.contains('(')
                    || trimmed.contains(')')
                    || trimmed.ends_with('\\')
                {
                    return false;
                }
                if let Some(rest) = trimmed.strip_prefix("import ") {
                    !rest.trim().is_empty()
                } else if let Some(rest) = trimmed.strip_prefix("from ") {
                    rest.contains(" import ") && !rest.trim_end().ends_with(" import")
                } else {
                    false
                }
            }
            ImportLang::Go => {
                if trimmed.contains("//") || trimmed.contains("/*") || trimmed.contains("*/") {
                    return false;
                }
                if in_go_block {
                    is_go_import_spec(trimmed)
                } else if let Some(rest) = trimmed.strip_prefix("import ") {
                    is_go_import_spec(rest.trim())
                } else {
                    false
                }
            }
        }
    }

    fn is_go_import_spec(spec: &str) -> bool {
        if spec.is_empty() || spec == "(" || spec == ")" {
            return false;
        }
        // Exclude side-effect `_ "pkg"` and dot `. "pkg"` imports.
        if spec.starts_with("_ ") || spec.starts_with(". ") {
            return false;
        }
        if spec.starts_with('"') && spec.ends_with('"') && spec.len() >= 2 {
            return !spec[1..spec.len() - 1].contains('"');
        }
        if let Some((alias, path)) = spec.split_once(' ') {
            let path = path.trim();
            !alias.is_empty()
                && alias.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && path.starts_with('"')
                && path.ends_with('"')
                && path.len() >= 2
                && !path[1..path.len() - 1].contains('"')
        } else {
            false
        }
    }

    // ── Lockfile Rule: package-lock.json / npm-shrinkwrap.json ──────────────

    fn resolve_package_lock_json(
        base: &str,
        ours: &str,
        theirs: &str,
        eol: LineEnding,
    ) -> Option<Vec<u8>> {
        let base_val: JsonValue = serde_json::from_str(base).ok()?;
        let ours_val: JsonValue = serde_json::from_str(ours).ok()?;
        let theirs_val: JsonValue = serde_json::from_str(theirs).ok()?;

        let base_obj = base_val.as_object()?;
        let ours_obj = ours_val.as_object()?;
        let theirs_obj = theirs_val.as_object()?;

        // Require matching lockfileVersion across all three stages.
        if base_obj.get("lockfileVersion") != ours_obj.get("lockfileVersion")
            || base_obj.get("lockfileVersion") != theirs_obj.get("lockfileVersion")
        {
            return None;
        }

        let merged = merge_package_lock_root(base_obj, ours_obj, theirs_obj)?;
        let merged_val = JsonValue::Object(merged);
        let mut rendered = serde_json::to_string_pretty(&merged_val).ok()?;
        if eol == LineEnding::Crlf {
            rendered = rendered.replace('\n', "\r\n");
        }
        if base.ends_with('\n') || ours.ends_with('\n') || theirs.ends_with('\n') {
            rendered.push_str(eol.as_str());
        }
        // Re-parse to guarantee structural validity.
        let _: JsonValue = serde_json::from_str(&rendered).ok()?;
        Some(rendered.into_bytes())
    }

    fn merge_package_lock_root(
        base: &JsonMap<String, JsonValue>,
        ours: &JsonMap<String, JsonValue>,
        theirs: &JsonMap<String, JsonValue>,
    ) -> Option<JsonMap<String, JsonValue>> {
        let mut all_keys: BTreeSet<&str> = BTreeSet::new();
        all_keys.extend(base.keys().map(String::as_str));
        all_keys.extend(ours.keys().map(String::as_str));
        all_keys.extend(theirs.keys().map(String::as_str));

        let mut out = JsonMap::new();
        for key in all_keys {
            let b = base.get(key);
            let o = ours.get(key);
            let t = theirs.get(key);
            let merged_val = match (b, o, t) {
                (Some(bv), Some(ov), Some(tv)) => {
                    if ov == tv {
                        ov.clone()
                    } else if ov == bv {
                        tv.clone()
                    } else if tv == bv {
                        ov.clone()
                    } else if key == "packages" {
                        JsonValue::Object(merge_packages_map(
                            bv.as_object()?,
                            ov.as_object()?,
                            tv.as_object()?,
                        )?)
                    } else if key == "dependencies" {
                        JsonValue::Object(merge_additive_json_map(
                            bv.as_object()?,
                            ov.as_object()?,
                            tv.as_object()?,
                        )?)
                    } else {
                        return None;
                    }
                }
                (None, Some(ov), None) => ov.clone(),
                (None, None, Some(tv)) => tv.clone(),
                (None, Some(ov), Some(tv)) => {
                    if ov == tv {
                        ov.clone()
                    } else if key == "packages" {
                        let empty = JsonMap::new();
                        JsonValue::Object(merge_packages_map(
                            &empty,
                            ov.as_object()?,
                            tv.as_object()?,
                        )?)
                    } else if key == "dependencies" {
                        let empty = JsonMap::new();
                        JsonValue::Object(merge_additive_json_map(
                            &empty,
                            ov.as_object()?,
                            tv.as_object()?,
                        )?)
                    } else {
                        return None;
                    }
                }
                // Deletions of top-level keys fail closed.
                _ => return None,
            };
            out.insert(key.to_string(), merged_val);
        }
        Some(out)
    }

    fn merge_packages_map(
        base: &JsonMap<String, JsonValue>,
        ours: &JsonMap<String, JsonValue>,
        theirs: &JsonMap<String, JsonValue>,
    ) -> Option<JsonMap<String, JsonValue>> {
        let mut all_keys: BTreeSet<&str> = BTreeSet::new();
        all_keys.extend(base.keys().map(String::as_str));
        all_keys.extend(ours.keys().map(String::as_str));
        all_keys.extend(theirs.keys().map(String::as_str));

        let mut out = JsonMap::new();
        for key in all_keys {
            let b = base.get(key);
            let o = ours.get(key);
            let t = theirs.get(key);
            let merged_val = match (b, o, t) {
                (Some(bv), Some(ov), Some(tv)) => {
                    if ov == tv {
                        ov.clone()
                    } else if ov == bv {
                        // Only theirs changed this existing entry; allow only if additive
                        // on root package `""`, otherwise fail closed on existing package edits.
                        if key.is_empty() {
                            JsonValue::Object(merge_root_package_entry(
                                bv.as_object()?,
                                ov.as_object()?,
                                tv.as_object()?,
                            )?)
                        } else {
                            return None;
                        }
                    } else if tv == bv {
                        if key.is_empty() {
                            JsonValue::Object(merge_root_package_entry(
                                bv.as_object()?,
                                ov.as_object()?,
                                tv.as_object()?,
                            )?)
                        } else {
                            return None;
                        }
                    } else if key.is_empty() {
                        JsonValue::Object(merge_root_package_entry(
                            bv.as_object()?,
                            ov.as_object()?,
                            tv.as_object()?,
                        )?)
                    } else {
                        return None;
                    }
                }
                (None, Some(ov), None) => ov.clone(),
                (None, None, Some(tv)) => tv.clone(),
                (None, Some(ov), Some(tv)) if ov == tv => ov.clone(),
                // Deletions or conflicting additions fail closed.
                _ => return None,
            };
            out.insert(key.to_string(), merged_val);
        }
        Some(out)
    }

    fn is_dep_map_key(key: &str) -> bool {
        matches!(
            key,
            "dependencies"
                | "devDependencies"
                | "optionalDependencies"
                | "peerDependencies"
                | "peerDependenciesMeta"
        )
    }

    fn merge_root_package_entry(
        base: &JsonMap<String, JsonValue>,
        ours: &JsonMap<String, JsonValue>,
        theirs: &JsonMap<String, JsonValue>,
    ) -> Option<JsonMap<String, JsonValue>> {
        let mut all_keys: BTreeSet<&str> = BTreeSet::new();
        all_keys.extend(base.keys().map(String::as_str));
        all_keys.extend(ours.keys().map(String::as_str));
        all_keys.extend(theirs.keys().map(String::as_str));

        let mut out = JsonMap::new();
        for key in all_keys {
            let b = base.get(key);
            let o = ours.get(key);
            let t = theirs.get(key);
            let merged_val = match (b, o, t) {
                (Some(bv), Some(ov), Some(tv)) => {
                    if ov == tv {
                        ov.clone()
                    } else if is_dep_map_key(key) {
                        JsonValue::Object(merge_additive_json_map(
                            bv.as_object()?,
                            ov.as_object()?,
                            tv.as_object()?,
                        )?)
                    } else {
                        return None;
                    }
                }
                (None, Some(ov), None) if is_dep_map_key(key) => ov.clone(),
                (None, None, Some(tv)) if is_dep_map_key(key) => tv.clone(),
                (None, Some(ov), Some(tv)) if is_dep_map_key(key) => {
                    if ov == tv {
                        ov.clone()
                    } else {
                        let empty = JsonMap::new();
                        JsonValue::Object(merge_additive_json_map(
                            &empty,
                            ov.as_object()?,
                            tv.as_object()?,
                        )?)
                    }
                }
                _ => return None,
            };
            out.insert(key.to_string(), merged_val);
        }
        Some(out)
    }

    /// Strictly additive 3-way merge of a JSON object map:
    /// - Existing keys from `base` must remain unchanged in both `ours` and `theirs`.
    /// - New keys added by `ours` or `theirs` are included; if added by both sides,
    ///   their values must be identical.
    fn merge_additive_json_map(
        base: &JsonMap<String, JsonValue>,
        ours: &JsonMap<String, JsonValue>,
        theirs: &JsonMap<String, JsonValue>,
    ) -> Option<JsonMap<String, JsonValue>> {
        let mut all_keys: BTreeSet<&str> = BTreeSet::new();
        all_keys.extend(base.keys().map(String::as_str));
        all_keys.extend(ours.keys().map(String::as_str));
        all_keys.extend(theirs.keys().map(String::as_str));

        let mut out = JsonMap::new();
        for key in all_keys {
            let merged_val = match (base.get(key), ours.get(key), theirs.get(key)) {
                (Some(bv), Some(ov), Some(tv)) if ov == bv && tv == bv => bv.clone(),
                (None, Some(ov), None) => ov.clone(),
                (None, None, Some(tv)) => tv.clone(),
                (None, Some(ov), Some(tv)) if ov == tv => ov.clone(),
                _ => return None,
            };
            out.insert(key.to_string(), merged_val);
        }
        Some(out)
    }

    // ── Lockfile Rule: Cargo.lock ────────────────────────────────────────────

    #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
    struct CargoPackageKey {
        name: String,
        version: String,
        source: Option<String>,
    }

    struct ParsedCargoLock {
        header: String,
        packages: BTreeMap<CargoPackageKey, String>,
    }

    fn parse_cargo_lock(content: &str) -> Option<ParsedCargoLock> {
        let (lines, _) = split_lines_normalized(content);
        let first_pkg = lines.iter().position(|l| l.trim() == "[[package]]")?;
        let header = lines[..first_pkg]
            .join("\n")
            .trim_end_matches('\n')
            .to_string();

        let mut packages: BTreeMap<CargoPackageKey, String> = BTreeMap::new();
        let mut i = first_pkg;
        while i < lines.len() {
            if lines[i].trim().is_empty() {
                i += 1;
                continue;
            }
            if lines[i].trim() != "[[package]]" {
                // Unknown section (e.g. `[metadata]`) -> fail closed.
                return None;
            }
            let start = i;
            i += 1;
            while i < lines.len() && !lines[i].trim().starts_with('[') {
                i += 1;
            }
            let mut end = i;
            while end > start && lines[end - 1].trim().is_empty() {
                end -= 1;
            }
            let stanza_lines = &lines[start..end];
            let key = parse_cargo_package_key(stanza_lines)?;
            let stanza = stanza_lines.join("\n");
            if packages.insert(key, stanza).is_some() {
                // Duplicate package key in the same file -> fail closed.
                return None;
            }
        }
        if packages.is_empty() {
            return None;
        }
        Some(ParsedCargoLock { header, packages })
    }

    fn parse_cargo_package_key(stanza: &[&str]) -> Option<CargoPackageKey> {
        let mut name = None;
        let mut version = None;
        let mut source = None;
        for &line in stanza.iter().skip(1) {
            let trimmed = line.trim();
            if let Some(val) = trimmed.strip_prefix("name = ") {
                name = Some(parse_toml_quoted_string(val)?);
            } else if let Some(val) = trimmed.strip_prefix("version = ") {
                version = Some(parse_toml_quoted_string(val)?);
            } else if let Some(val) = trimmed.strip_prefix("source = ") {
                source = Some(parse_toml_quoted_string(val)?);
            }
        }
        Some(CargoPackageKey {
            name: name?,
            version: version?,
            source,
        })
    }

    fn parse_toml_quoted_string(raw: &str) -> Option<String> {
        let trimmed = raw.trim();
        if trimmed.len() < 2 || !trimmed.starts_with('"') || !trimmed.ends_with('"') {
            return None;
        }
        let inner = &trimmed[1..trimmed.len() - 1];
        if inner.contains('"') {
            return None;
        }
        Some(inner.to_string())
    }

    fn resolve_cargo_lock(
        base: &str,
        ours: &str,
        theirs: &str,
        eol: LineEnding,
    ) -> Option<Vec<u8>> {
        let b = parse_cargo_lock(base)?;
        let o = parse_cargo_lock(ours)?;
        let t = parse_cargo_lock(theirs)?;

        if b.header != o.header || b.header != t.header {
            return None;
        }

        let mut all_keys: BTreeSet<&CargoPackageKey> = BTreeSet::new();
        all_keys.extend(b.packages.keys());
        all_keys.extend(o.packages.keys());
        all_keys.extend(t.packages.keys());

        let mut merged_stanzas: Vec<String> = Vec::with_capacity(all_keys.len());
        for key in all_keys {
            let stanza = match (
                b.packages.get(key),
                o.packages.get(key),
                t.packages.get(key),
            ) {
                (Some(bs), Some(os), Some(ts)) => {
                    if os == ts {
                        os.clone()
                    } else {
                        merge_cargo_stanza_dependencies(bs, os, ts)?
                    }
                }
                (None, Some(os), None) => os.clone(),
                (None, None, Some(ts)) => ts.clone(),
                (None, Some(os), Some(ts)) if os == ts => os.clone(),
                // Deletions or conflicting additions fail closed.
                _ => return None,
            };
            merged_stanzas.push(stanza);
        }

        let sep = eol.as_str();
        let mut out = String::new();
        if !b.header.is_empty() {
            out.push_str(&b.header.replace('\n', sep));
            out.push_str(sep);
            out.push_str(sep);
        }
        for (idx, stanza) in merged_stanzas.iter().enumerate() {
            if idx > 0 {
                out.push_str(sep);
            }
            out.push_str(&stanza.replace('\n', sep));
            out.push_str(sep);
        }
        Some(out.into_bytes())
    }

    /// Reconciles an existing `Cargo.lock` `[[package]]` stanza when all fields
    /// outside `dependencies = [...]` are identical and both sides only added
    /// entries to `dependencies = [...]`.
    fn merge_cargo_stanza_dependencies(base: &str, ours: &str, theirs: &str) -> Option<String> {
        let (b_pre, b_deps, b_post) = split_cargo_stanza_deps(base)?;
        let (o_pre, o_deps, o_post) = split_cargo_stanza_deps(ours)?;
        let (t_pre, t_deps, t_post) = split_cargo_stanza_deps(theirs)?;

        if b_pre != o_pre || b_pre != t_pre || b_post != o_post || b_post != t_post {
            return None;
        }
        // Strictly additive: every base dependency must remain in both ours and theirs.
        if !b_deps
            .iter()
            .all(|d| o_deps.contains(d) && t_deps.contains(d))
        {
            return None;
        }
        let mut merged: BTreeSet<&str> = BTreeSet::new();
        merged.extend(b_deps.iter().map(String::as_str));
        merged.extend(o_deps.iter().map(String::as_str));
        merged.extend(t_deps.iter().map(String::as_str));

        let mut lines: Vec<String> = Vec::new();
        if !b_pre.is_empty() {
            lines.push(b_pre);
        }
        lines.push("dependencies = [".to_string());
        for dep in merged {
            lines.push(format!(" \"{dep}\","));
        }
        lines.push("]".to_string());
        if !b_post.is_empty() {
            lines.push(b_post);
        }
        Some(lines.join("\n"))
    }

    fn split_cargo_stanza_deps(stanza: &str) -> Option<(String, BTreeSet<String>, String)> {
        let lines: Vec<&str> = stanza.lines().collect();
        let dep_start = lines.iter().position(|l| l.trim() == "dependencies = [");
        let Some(start) = dep_start else {
            return Some((stanza.to_string(), BTreeSet::new(), String::new()));
        };
        let end = lines[start + 1..]
            .iter()
            .position(|l| l.trim() == "]")
            .map(|rel| start + 1 + rel)?;

        let mut deps = BTreeSet::new();
        for &line in &lines[start + 1..end] {
            let trimmed = line.trim().trim_end_matches(',');
            let parsed = parse_toml_quoted_string(trimmed)?;
            deps.insert(parsed);
        }
        let pre = lines[..start].join("\n");
        let post = lines[end + 1..].join("\n");
        Some((pre, deps, post))
    }
}

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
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

    /// The in-process "absent" shortcut must still see a proposal ref once
    /// it is packed, through a pooled handle that read it while it was loose,
    /// and must see it gone once it is deleted from packed-refs.
    #[test]
    fn exact_proposal_ref_is_read_the_same_loose_packed_and_deleted() {
        let (_dir, repo) = init_test_repo();
        let oid = commit_file(&repo, "a.txt", "a\n", "a");
        let ref_name = format!("{PROPOSAL_REF_PREFIX}0123456789abcdef/{oid}");
        crate::test_support::git_in(&repo, &["update-ref", &ref_name, &oid]);

        let loose = read_exact_proposal_ref(&repo, &ref_name).unwrap();
        assert_eq!(loose.as_ref().map(|(o, _)| o.as_str()), Some(oid.as_str()));

        crate::test_support::git_in(&repo, &["pack-refs", "--all"]);
        let packed = read_exact_proposal_ref(&repo, &ref_name).unwrap();
        assert_eq!(packed, loose, "a packed proposal ref must still be found");

        crate::test_support::git_in(&repo, &["update-ref", "-d", &ref_name]);
        assert_eq!(read_exact_proposal_ref(&repo, &ref_name).unwrap(), None);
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
    fn mechanical_resolver_merges_additive_imports_for_ts_rust_python_go() {
        // TypeScript additive imports (sorted & deduplicated)
        let ts_base = b"import { alpha } from './alpha';\n\nexport const v = 1;\n";
        let ts_ours = b"import { alpha } from './alpha';\nimport { zebra } from './zebra';\nimport { common } from './common';\n\nexport const v = 1;\n";
        let ts_theirs = b"import { alpha } from './alpha';\nimport { beta } from './beta';\nimport { common } from './common';\n\nexport const v = 1;\n";
        let (rule, out) = mechanical_resolver::resolve_mechanical_stages(
            "src/index.ts",
            ts_base,
            ts_ours,
            ts_theirs,
        )
        .expect("TS additive imports should resolve");
        assert_eq!(rule, "imports");
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "import { alpha } from './alpha';\nimport { beta } from './beta';\nimport { common } from './common';\nimport { zebra } from './zebra';\n\nexport const v = 1;\n"
        );

        // Rust additive `use` statements
        let rs_base = b"use std::path::Path;\n\nfn main() {}\n";
        let rs_ours = b"use std::path::Path;\nuse std::sync::Mutex;\n\nfn main() {}\n";
        let rs_theirs = b"use std::path::Path;\nuse std::collections::HashMap;\n\nfn main() {}\n";
        let (rule, out) = mechanical_resolver::resolve_mechanical_stages(
            "src/lib.rs",
            rs_base,
            rs_ours,
            rs_theirs,
        )
        .expect("Rust additive imports should resolve");
        assert_eq!(rule, "imports");
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "use std::collections::HashMap;\nuse std::path::Path;\nuse std::sync::Mutex;\n\nfn main() {}\n"
        );

        // Python additive imports
        let py_base = b"import os\n\ndef run():\n    pass\n";
        let py_ours = b"import os\nimport sys\n\ndef run():\n    pass\n";
        let py_theirs = b"import os\nfrom pathlib import Path\n\ndef run():\n    pass\n";
        let (_, out) = mechanical_resolver::resolve_mechanical_stages(
            "app/main.py",
            py_base,
            py_ours,
            py_theirs,
        )
        .expect("Python additive imports should resolve");
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "from pathlib import Path\nimport os\nimport sys\n\ndef run():\n    pass\n"
        );

        // Go parenthesized import block
        let go_base = b"package main\n\nimport (\n\t\"fmt\"\n)\n\nfunc main() {}\n";
        let go_ours = b"package main\n\nimport (\n\t\"fmt\"\n\t\"os\"\n)\n\nfunc main() {}\n";
        let go_theirs =
            b"package main\n\nimport (\n\t\"fmt\"\n\t\"context\"\n)\n\nfunc main() {}\n";
        let (_, out) = mechanical_resolver::resolve_mechanical_stages(
            "cmd/main.go",
            go_base,
            go_ours,
            go_theirs,
        )
        .expect("Go additive import block should resolve");
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "package main\n\nimport (\n\t\"context\"\n\t\"fmt\"\n\t\"os\"\n)\n\nfunc main() {}\n"
        );
    }

    #[test]
    fn mechanical_resolver_fails_closed_on_non_import_edits_deletions_side_effects_and_binary() {
        // Edit outside import block -> fail closed
        let base = b"import { a } from './a';\n\nexport const x = 1;\n";
        let ours = b"import { a } from './a';\nimport { b } from './b';\n\nexport const x = 2;\n";
        let theirs = b"import { a } from './a';\nimport { c } from './c';\n\nexport const x = 3;\n";
        assert!(
            mechanical_resolver::resolve_mechanical_stages("src/index.ts", base, ours, theirs)
                .is_none()
        );

        // Deleting an existing base import -> fail closed
        let del_base =
            b"import { a } from './a';\nimport { keep } from './keep';\n\nexport const x = 1;\n";
        let del_ours =
            b"import { a } from './a';\nimport { b } from './b';\n\nexport const x = 1;\n";
        let del_theirs = b"import { a } from './a';\nimport { keep } from './keep';\nimport { c } from './c';\n\nexport const x = 1;\n";
        assert!(mechanical_resolver::resolve_mechanical_stages(
            "src/index.ts",
            del_base,
            del_ours,
            del_theirs
        )
        .is_none());

        // Side-effect import (`import './polyfill';`) -> fail closed
        let se_base = b"import { a } from './a';\n";
        let se_ours = b"import { a } from './a';\nimport './polyfill';\n";
        let se_theirs = b"import { a } from './a';\nimport { b } from './b';\n";
        assert!(mechanical_resolver::resolve_mechanical_stages(
            "src/index.ts",
            se_base,
            se_ours,
            se_theirs
        )
        .is_none());

        // Multi-line import -> fail closed
        let ml_base = b"import { a } from './a';\n";
        let ml_ours = b"import { a } from './a';\nimport {\n  b,\n} from './b';\n";
        let ml_theirs = b"import { a } from './a';\nimport { c } from './c';\n";
        assert!(mechanical_resolver::resolve_mechanical_stages(
            "src/index.ts",
            ml_base,
            ml_ours,
            ml_theirs
        )
        .is_none());

        // Binary content (NUL byte) -> fail closed
        assert!(mechanical_resolver::resolve_mechanical_stages(
            "src/index.ts",
            b"import { a } from './a';\0\n",
            b"import { a } from './a';\nimport { b } from './b';\n",
            b"import { a } from './a';\nimport { c } from './c';\n",
        )
        .is_none());
    }

    #[test]
    fn mechanical_resolver_reconciles_package_lock_json_and_fails_closed_on_conflicts() {
        let base = br#"{
  "name": "demo",
  "version": "1.0.0",
  "lockfileVersion": 3,
  "requires": true,
  "packages": {
    "": {
      "name": "demo",
      "version": "1.0.0",
      "dependencies": {
        "base-pkg": "^1.0.0"
      }
    },
    "node_modules/base-pkg": {
      "version": "1.0.0"
    }
  }
}
"#;
        let ours = br#"{
  "name": "demo",
  "version": "1.0.0",
  "lockfileVersion": 3,
  "requires": true,
  "packages": {
    "": {
      "name": "demo",
      "version": "1.0.0",
      "dependencies": {
        "base-pkg": "^1.0.0",
        "ours-pkg": "^2.0.0"
      }
    },
    "node_modules/base-pkg": {
      "version": "1.0.0"
    },
    "node_modules/ours-pkg": {
      "version": "2.0.0"
    }
  }
}
"#;
        let theirs = br#"{
  "name": "demo",
  "version": "1.0.0",
  "lockfileVersion": 3,
  "requires": true,
  "packages": {
    "": {
      "name": "demo",
      "version": "1.0.0",
      "dependencies": {
        "base-pkg": "^1.0.0",
        "theirs-pkg": "^3.0.0"
      }
    },
    "node_modules/base-pkg": {
      "version": "1.0.0"
    },
    "node_modules/theirs-pkg": {
      "version": "3.0.0"
    }
  }
}
"#;

        let (rule, bytes) =
            mechanical_resolver::resolve_mechanical_stages("package-lock.json", base, ours, theirs)
                .expect("additive non-overlapping package-lock.json should resolve");
        assert_eq!(rule, "lockfile:package-lock.json");
        let parsed: serde_json::Value = serde_json::from_slice(&bytes).expect("valid JSON");
        assert_eq!(parsed["packages"][""]["dependencies"]["base-pkg"], "^1.0.0");
        assert_eq!(parsed["packages"][""]["dependencies"]["ours-pkg"], "^2.0.0");
        assert_eq!(
            parsed["packages"][""]["dependencies"]["theirs-pkg"],
            "^3.0.0"
        );
        assert_eq!(
            parsed["packages"]["node_modules/ours-pkg"]["version"],
            "2.0.0"
        );
        assert_eq!(
            parsed["packages"]["node_modules/theirs-pkg"]["version"],
            "3.0.0"
        );

        // Conflicting versions for the same newly added package -> fail closed
        let conflict_theirs = br#"{
  "name": "demo",
  "version": "1.0.0",
  "lockfileVersion": 3,
  "requires": true,
  "packages": {
    "": {
      "name": "demo",
      "version": "1.0.0",
      "dependencies": {
        "base-pkg": "^1.0.0",
        "ours-pkg": "^9.0.0"
      }
    },
    "node_modules/base-pkg": {
      "version": "1.0.0"
    },
    "node_modules/ours-pkg": {
      "version": "9.0.0"
    }
  }
}
"#;
        assert!(mechanical_resolver::resolve_mechanical_stages(
            "package-lock.json",
            base,
            ours,
            conflict_theirs
        )
        .is_none());

        // Malformed JSON -> fail closed
        assert!(mechanical_resolver::resolve_mechanical_stages(
            "package-lock.json",
            base,
            b"{invalid json",
            theirs
        )
        .is_none());
    }

    #[test]
    fn mechanical_resolver_reconciles_cargo_lock_and_fails_closed_on_conflicts() {
        let base = b"# This file is automatically @generated by Cargo.\nversion = 3\n\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\n \"alpha\",\n]\n\n[[package]]\nname = \"alpha\"\nversion = \"1.0.0\"\n";
        let ours = b"# This file is automatically @generated by Cargo.\nversion = 3\n\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\n \"alpha\",\n \"gamma\",\n]\n\n[[package]]\nname = \"alpha\"\nversion = \"1.0.0\"\n\n[[package]]\nname = \"gamma\"\nversion = \"0.3.0\"\n";
        let theirs = b"# This file is automatically @generated by Cargo.\nversion = 3\n\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\n \"alpha\",\n \"beta\",\n]\n\n[[package]]\nname = \"alpha\"\nversion = \"1.0.0\"\n\n[[package]]\nname = \"beta\"\nversion = \"0.2.0\"\n";

        let (rule, bytes) =
            mechanical_resolver::resolve_mechanical_stages("Cargo.lock", base, ours, theirs)
                .expect("additive Cargo.lock should resolve");
        assert_eq!(rule, "lockfile:Cargo.lock");
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.contains(" \"alpha\",\n \"beta\",\n \"gamma\",\n"));
        assert!(text.contains("name = \"beta\"\nversion = \"0.2.0\""));
        assert!(text.contains("name = \"gamma\"\nversion = \"0.3.0\""));

        // Conflicting stanza body for the same package key -> fail closed
        let conflict_theirs = b"# This file is automatically @generated by Cargo.\nversion = 3\n\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\n \"alpha\",\n \"gamma\",\n]\n\n[[package]]\nname = \"alpha\"\nversion = \"1.0.0\"\n\n[[package]]\nname = \"gamma\"\nversion = \"0.3.0\"\nchecksum = \"different\"\n";
        assert!(mechanical_resolver::resolve_mechanical_stages(
            "Cargo.lock",
            base,
            ours,
            conflict_theirs
        )
        .is_none());
    }

    #[test]
    fn mechanical_resolver_rejects_symlinks_and_marker_contaminated_output() {
        let (_dir, repo) = init_test_repo();
        let symlink_conflict = ExtractedConflictFile {
            key: ConflictFileKey::new(
                "src/index.ts",
                "a".repeat(40),
                "b".repeat(40),
                "c".repeat(40),
                "120000",
                "120000",
                "120000",
            ),
            stages: Vec::new(),
            conflict_blob_bytes: None,
            conflict_blob_mode: Some("120000".to_string()),
        };
        assert!(
            mechanical_resolver::try_resolve_mechanical_conflict(&repo, &symlink_conflict)
                .is_none()
        );

        // validate_resolved_bytes rejects buffers containing conflict markers
        assert!(mechanical_resolver::validate_resolved_bytes(
            &repo,
            "src/index.ts",
            b"<<<<<<< ours\nimport { a } from './a';\n=======\nimport { b } from './b';\n>>>>>>> theirs\n"
        )
        .is_none());
        assert!(mechanical_resolver::validate_resolved_bytes(
            &repo,
            "src/index.ts",
            b"import { a } from './a';\nimport { b } from './b';\n"
        )
        .is_some());
    }

    #[test]
    fn materialize_resolved_tree_in_quarantine_updates_nested_blob_without_mutating_worktree() {
        let (_dir, repo) = init_test_repo();
        let _base = commit_file(&repo, "keep.txt", "keep\n", "base keep");
        let base_head = commit_file(
            &repo,
            "src/imports.rs",
            "use std::collections::HashMap;\n\nfn main() {}\n",
            "base imports",
        );
        crate::test_support::git_in(&repo, &["checkout", "-b", "feat"]);
        let feat = commit_file(
            &repo,
            "src/imports.rs",
            "use std::collections::HashMap;\nuse std::io;\n\nfn main() {}\n",
            "feat imports",
        );
        crate::test_support::git_in(&repo, &["checkout", "main"]);
        let tip = commit_file(
            &repo,
            "src/imports.rs",
            "use std::collections::HashMap;\nuse std::fs;\n\nfn main() {}\n",
            "main imports",
        );
        assert_ne!(base_head, tip);

        let worktree_before = fs::read_to_string(repo.join("src/imports.rs")).unwrap();
        let quarantine = ObjectQuarantine::new(&repo).unwrap();
        let alternates = quarantine_alternates(&repo).unwrap();
        let inspection =
            inspect_merge_conflicts_in_quarantine(&repo, &quarantine, &alternates, &tip, &feat)
                .unwrap();
        assert!(!inspection.clean);
        assert_eq!(inspection.conflicts.len(), 1);

        let resolved_text =
            "use std::collections::HashMap;\nuse std::fs;\nuse std::io;\n\nfn main() {}\n";
        let candidate_tree = materialize_resolved_tree_in_quarantine(
            &repo,
            &quarantine,
            &alternates,
            &inspection.merged_tree_oid,
            &[ProposedFileInput {
                path: "src/imports.rs".to_string(),
                mode: "100644".to_string(),
                bytes: resolved_text.as_bytes().to_vec(),
            }],
        )
        .unwrap();
        assert!(is_full_lowercase_oid(&candidate_tree));
        assert_ne!(candidate_tree, inspection.merged_tree_oid);

        let (mode, bytes) = read_blob_from_quarantined_tree(
            &repo,
            &quarantine,
            &alternates,
            &candidate_tree,
            "src/imports.rs",
        )
        .unwrap();
        assert_eq!(mode.as_deref(), Some("100644"));
        assert_eq!(bytes.as_deref(), Some(resolved_text.as_bytes()));

        let (_, kept) = read_blob_from_quarantined_tree(
            &repo,
            &quarantine,
            &alternates,
            &candidate_tree,
            "keep.txt",
        )
        .unwrap();
        assert_eq!(kept.as_deref(), Some(b"keep\n".as_slice()));
        assert_eq!(
            fs::read_to_string(repo.join("src/imports.rs")).unwrap(),
            worktree_before,
            "quarantined materialization must not mutate working tree"
        );
    }

    #[test]
    fn scoped_tree_verification_cache_scopes_by_key_and_is_thread_safe() {
        let mut verdicts = ConflictVerdictCache::default();
        let tree_a = "a".repeat(40);
        let tree_b = "b".repeat(40);
        let policy_narrow = ScratchVerificationPolicy::AcceptNarrowed;
        let policy_full = ScratchVerificationPolicy::RequireFullSuite;
        let fp_1 = "runner-fp-1";
        let fp_2 = "runner-fp-2";

        // Invalid OIDs are ignored fail-closed.
        assert!(verdicts
            .mark_verified_tree(
                "not-an-oid",
                policy_narrow,
                fp_1,
                ScratchVerifyOutcome::FullSuitePassed
            )
            .is_err());
        assert!(verdicts
            .verified_tree_outcome("not-an-oid", policy_narrow, fp_1)
            .is_none());

        // Scoped by (tree_oid, policy, runner_fingerprint).
        verdicts
            .mark_verified_tree(
                &tree_a,
                policy_narrow,
                fp_1,
                ScratchVerifyOutcome::NarrowedPassed,
            )
            .expect("valid tree OID must insert");
        assert_eq!(
            verdicts.verified_tree_outcome(&tree_a, policy_narrow, fp_1),
            Some(ScratchVerifyOutcome::NarrowedPassed)
        );
        assert!(verdicts
            .verified_tree_outcome(&tree_a, policy_full, fp_1)
            .is_none());
        assert!(verdicts
            .verified_tree_outcome(&tree_a, policy_narrow, fp_2)
            .is_none());
        assert!(verdicts
            .verified_tree_outcome(&tree_b, policy_narrow, fp_1)
            .is_none());

        // Upgrading NarrowedPassed -> FullSuitePassed succeeds, but FullSuitePassed -> NarrowedPassed never downgrades.
        verdicts
            .mark_verified_tree(
                &tree_a,
                policy_narrow,
                fp_1,
                ScratchVerifyOutcome::FullSuitePassed,
            )
            .expect("upgrade must succeed");
        assert_eq!(
            verdicts.verified_tree_outcome(&tree_a, policy_narrow, fp_1),
            Some(ScratchVerifyOutcome::FullSuitePassed)
        );
        verdicts
            .mark_verified_tree(
                &tree_a,
                policy_narrow,
                fp_1,
                ScratchVerifyOutcome::NarrowedPassed,
            )
            .expect("non-downgrade insert must succeed");
        assert_eq!(
            verdicts.verified_tree_outcome(&tree_a, policy_narrow, fp_1),
            Some(ScratchVerifyOutcome::FullSuitePassed)
        );

        // Concurrent multi-thread reads/writes on shared ScopedTreeVerificationCache.
        let shared = verdicts.scoped_tree_cache();
        let handles: Vec<_> = (0..8)
            .map(|tid| {
                let cache = shared.clone();
                std::thread::spawn(move || {
                    for iter in 0..32 {
                        let oid = format!("{tid:02x}{iter:02x}{}", "0".repeat(36));
                        let outcome = if iter % 2 == 0 {
                            ScratchVerifyOutcome::FullSuitePassed
                        } else {
                            ScratchVerifyOutcome::NarrowedPassed
                        };
                        cache
                            .insert(&oid, policy_narrow, fp_1, outcome)
                            .expect("valid OID must insert");
                        let rec = cache
                            .get(&oid, policy_narrow, fp_1)
                            .expect("inserted entry must be readable");
                        assert_eq!(rec, outcome);
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().expect("worker thread must not panic");
        }
        assert!(shared.len() > 8 * 32);
    }

    #[test]
    fn conflict_verdict_cache_scopes_verified_trees_by_policy_and_fingerprint() {
        let mut cache = ConflictVerdictCache::new();
        let tree_oid = "0123456789abcdef0123456789abcdef01234567";
        let fp_a = "aaaa1111";
        let fp_b = "bbbb2222";

        // Reject invalid OID, empty fingerprint, or outcome that fails policy.
        assert!(cache
            .mark_verified_tree(
                "not-an-oid",
                ScratchVerificationPolicy::AcceptNarrowed,
                fp_a,
                ScratchVerifyOutcome::FullSuitePassed,
            )
            .is_err());
        assert!(cache
            .mark_verified_tree(
                tree_oid,
                ScratchVerificationPolicy::AcceptNarrowed,
                "   ",
                ScratchVerifyOutcome::FullSuitePassed,
            )
            .is_err());
        assert!(cache
            .mark_verified_tree(
                tree_oid,
                ScratchVerificationPolicy::RequireFullSuite,
                fp_a,
                ScratchVerifyOutcome::NarrowedPassed,
            )
            .is_err());
        assert!(cache
            .mark_verified_tree(
                tree_oid,
                ScratchVerificationPolicy::PromoteToFullSuite,
                fp_a,
                ScratchVerifyOutcome::NarrowedPassed,
            )
            .is_err());

        // Record NarrowedPassed under AcceptNarrowed + fp_a.
        cache
            .mark_verified_tree(
                tree_oid,
                ScratchVerificationPolicy::AcceptNarrowed,
                fp_a,
                ScratchVerifyOutcome::NarrowedPassed,
            )
            .expect("NarrowedPassed is valid under AcceptNarrowed");

        assert_eq!(
            cache.verified_tree_outcome(tree_oid, ScratchVerificationPolicy::AcceptNarrowed, fp_a,),
            Some(ScratchVerifyOutcome::NarrowedPassed)
        );
        assert!(cache.is_tree_verified(tree_oid, ScratchVerificationPolicy::AcceptNarrowed, fp_a));

        // Policy mismatch and fingerprint mismatch must miss.
        assert_eq!(
            cache.verified_tree_outcome(
                tree_oid,
                ScratchVerificationPolicy::RequireFullSuite,
                fp_a,
            ),
            None
        );
        assert_eq!(
            cache.verified_tree_outcome(
                tree_oid,
                ScratchVerificationPolicy::PromoteToFullSuite,
                fp_a,
            ),
            None
        );
        assert_eq!(
            cache.verified_tree_outcome(tree_oid, ScratchVerificationPolicy::AcceptNarrowed, fp_b,),
            None
        );

        // Upgrading same key to FullSuitePassed succeeds and is never downgraded back.
        cache
            .mark_verified_tree(
                tree_oid,
                ScratchVerificationPolicy::AcceptNarrowed,
                fp_a,
                ScratchVerifyOutcome::FullSuitePassed,
            )
            .unwrap();
        assert_eq!(
            cache.verified_tree_outcome(tree_oid, ScratchVerificationPolicy::AcceptNarrowed, fp_a,),
            Some(ScratchVerifyOutcome::FullSuitePassed)
        );
        cache
            .mark_verified_tree(
                tree_oid,
                ScratchVerificationPolicy::AcceptNarrowed,
                fp_a,
                ScratchVerifyOutcome::NarrowedPassed,
            )
            .unwrap();
        assert_eq!(
            cache.verified_tree_outcome(tree_oid, ScratchVerificationPolicy::AcceptNarrowed, fp_a,),
            Some(ScratchVerifyOutcome::FullSuitePassed),
            "FullSuitePassed must never be downgraded to NarrowedPassed"
        );
    }
}
