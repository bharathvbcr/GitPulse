// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Strictly local, workflow-agnostic diff-deduplication engine.
//!
//! Operates exclusively on local Git objects (`git diff` into `git patch-id --stable`,
//! and for the rest `gix`, or `git diff` and `git cat-file` where `gix` might read
//! something else than git) with zero forge API calls and zero requirement
//! on `refs/waylode/pr/` refs. Any `(base_rev, head_rev)` pair — parallel worktree
//! lanes in `LandQueue`, Best-of-N race candidates, local PR triage batches, or
//! fetched PR clusters — can be fingerprinted and clustered through this module.
//!
//! Produces two deterministic stages and two strictly advisory stages:
//! - Stage 1 (`PatchId`): canonical `git patch-id --stable` over `git diff <base> <head>`.
//! - Stage 2a (`Type1Exact`): delta-scoped comment-stripped token diff per changed AST
//!   file (formatting-insensitive for brace-delimited languages, semantic indentation-
//!   preserving for Python/Ruby, identifier/literal/attribute/modifier/import-sensitive,
//!   and enclosing-symbol-scoped so edits to unrelated symbols on drifted base commits
//!   do not break exact matching while identical edits in distinct symbols do not collide).
//!   Fails closed (`complete = false`) on JS tree-sitter parse errors or lexical errors.
//! - Stage 2b (`Type2Structural`, advisory only): identifier- and literal-normalized
//!   signatures for changed symbol bodies with `nodes >= MIN_SIGNATURE_NODES` (32).
//! - Stage 2c (`Type3NearClone`, advisory only): 32-lane MinHash shingle `sketch`
//!   for Jaccard near-clone similarity estimation.
//! - `non_ast_digest`: SHA-256 over raw bytes of non-AST, binary, or deleted files.
//!
//! Automated deduplication (`AlreadyLanded` / `CloseDuplicate`) is ONLY permitted on
//! Stage-1 `PatchId` or Stage-2 `Type1Exact` with equal `non_ast_digest`. Type-2 and
//! Type-3 matches are strictly advisory.

use crate::engine::git_cli::{git, git_with_stdin};
use crate::engine::gix_diff_stat::MAX_INPROCESS_BLOB_BYTES;
use crate::ipc_error::CommandError;
use devmap_extract::model::{BodySignature, SHINGLE_SKETCH_LEN};
use gix::object::tree::EntryKind;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

/// Minimum AST/token node count required before emitting a structural signature
/// and MinHash sketch (matches `devmap_extract::MIN_SIGNATURE_NODES`).
pub const MIN_SIGNATURE_NODES: u32 = 32;

/// Default Jaccard similarity threshold for Type-3 advisory near-clone matching.
pub const DEFAULT_TYPE3_THRESHOLD: f64 = 0.65;

const FNV_OFFSET_BASIS: u64 = 0xcbf29ce484222325;
const FNV_PRIME: u64 = 0x100000001b3;
const SHINGLE_WINDOW: usize = 5;

/// Upper bound on Myers edit distance before falling back to a single-hunk
/// replacement so adversarial or generated mega-diffs stay bounded in CPU/RAM.
const MAX_MYERS_EDIT_DISTANCE: usize = 2048;

/// Deterministic AST diff-fingerprint for `<base_rev>..<head_rev>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffFingerprint {
    pub base_sha: String,
    pub head_sha: String,
    pub type1_hash: String,
    pub type2_hash: String,
    pub non_ast_digest: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sketch: Option<[u32; SHINGLE_SKETCH_LEN]>,
    pub signed_body_count: usize,
    pub symbol_count: usize,
    pub complete: bool,
}

/// Classification of pairwise Stage-2 AST comparison between two diffs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AstMatchKind {
    None,
    /// Exact delta-scoped AST match (comment/whitespace invariant) AND identical
    /// `non_ast_digest`. Eligible for deterministic deduplication.
    Type1Exact,
    /// Structural/rename AST match (advisory only; never auto-deduplicated).
    Type2Structural,
    /// MinHash Jaccard near-clone match (advisory only; never auto-deduplicated).
    Type3NearClone,
}

/// Pairwise Stage-2 comparison result between two [`DiffFingerprint`]s.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AstMatchResult {
    pub kind: AstMatchKind,
    pub similarity: f64,
    pub non_ast_match: bool,
}

/// Arbitrary `(base_rev, head_rev)` diff candidate supplied to the shared local
/// deduplication service (worktree lanes, Best-of-N candidates, PR refs, etc.).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffCandidate {
    pub id: String,
    pub base_rev: String,
    pub head_rev: String,
}

/// Combined Stage-1 (`git patch-id --stable`) and Stage-2 AST fingerprint for a
/// single `(base_rev, head_rev)` diff candidate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateFingerprint {
    pub id: String,
    pub patch_id: String,
    pub is_empty_diff: bool,
    pub ast: Option<DiffFingerprint>,
}

/// Classification of a duplicate or near-clone cluster emitted by
/// [`cluster_diff_candidates`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DedupMatchKind {
    /// Stage-1 canonical `git patch-id --stable` match (deterministic).
    PatchId,
    /// Stage-2 delta-scoped Type-1 exact AST match with equal `non_ast_digest`
    /// (deterministic).
    Type1Exact,
    /// Stage-2 Type-2 structural/rename AST match (advisory only).
    Type2Structural,
    /// Stage-2 Type-3 MinHash Jaccard near-clone match (advisory only).
    Type3NearClone,
}

impl DedupMatchKind {
    /// Returns `true` only for deterministic stages (`PatchId` and `Type1Exact`)
    /// that are permitted to drive automated deduplication (`AlreadyLanded` /
    /// `CloseDuplicate`).
    pub fn is_deterministic(self) -> bool {
        matches!(self, Self::PatchId | Self::Type1Exact)
    }
}

/// Group of duplicate or near-clone diff candidates discovered locally.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DedupCluster {
    pub match_kind: DedupMatchKind,
    pub deterministic: bool,
    pub similarity: f64,
    pub canonical_id: String,
    pub member_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint_hash: Option<String>,
}

/// Local deduplication report grouping arbitrary diff candidates into
/// deterministic (`PatchId`, `Type1Exact`) and strictly advisory
/// (`Type2Structural`, `Type3NearClone`) clusters.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DedupReport {
    pub deterministic_clusters: Vec<DedupCluster>,
    pub advisory_clusters: Vec<DedupCluster>,
}

/// Returns the deterministic Type-1 key `(type1_hash, non_ast_digest)` when
/// `fp` is complete and carries a non-empty `type1_hash`.
pub fn deterministic_type1_key(fp: &DiffFingerprint) -> Option<(&str, &str)> {
    if fp.complete && !fp.type1_hash.is_empty() {
        Some((fp.type1_hash.as_str(), fp.non_ast_digest.as_str()))
    } else {
        None
    }
}

/// Computes canonical `git patch-id --stable` over `git diff <base> <head>`.
/// Returns `(patch_id, is_empty_diff)`.
pub fn compute_canonical_patch_id(
    repo: &Path,
    base: &str,
    head: &str,
) -> Result<(String, bool), CommandError> {
    let diff_bytes = git(
        repo,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--binary",
            // Submodules are listed whatever `.gitmodules` says.
            "--ignore-submodules=none",
            base,
            head,
        ],
    )?;
    if diff_bytes.is_empty() {
        return Ok(("empty".to_string(), true));
    }

    let output = git_with_stdin(repo, &["patch-id", "--stable"], &diff_bytes)?;
    let stdout = String::from_utf8_lossy(&output);
    let patch_id = stdout
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    if patch_id.is_empty() {
        Ok(("empty".to_string(), true))
    } else {
        Ok((patch_id, false))
    }
}

/// Computes both Stage-1 `git patch-id --stable` and Stage-2 AST
/// [`DiffFingerprint`] for an arbitrary local `(base_rev, head_rev)` pair.
pub fn compute_candidate_fingerprint(
    repo: &Path,
    id: impl Into<String>,
    base_rev: &str,
    head_rev: &str,
) -> Result<CandidateFingerprint, CommandError> {
    let (patch_id, is_empty_diff) = compute_canonical_patch_id(repo, base_rev, head_rev)?;
    let ast = if is_empty_diff {
        None
    } else {
        compute_diff_fingerprint(repo, base_rev, head_rev).ok()
    };
    Ok(CandidateFingerprint {
        id: id.into(),
        patch_id,
        is_empty_diff,
        ast,
    })
}

/// Clusters arbitrary `(base_rev, head_rev)` diff candidates strictly against
/// local Git objects (zero forge API calls).
///
/// Only non-empty diffs with at least 2 matching candidates are emitted as
/// duplicate clusters. Deterministic clusters (`PatchId`, `Type1Exact`) are kept
/// strictly separate from advisory clusters (`Type2Structural`, `Type3NearClone`).
pub fn cluster_diff_candidates(
    repo: &Path,
    candidates: &[DiffCandidate],
    type3_threshold: f64,
) -> Result<DedupReport, CommandError> {
    if candidates.len() < 2 {
        return Ok(DedupReport::default());
    }

    let mut fingerprints = Vec::with_capacity(candidates.len());
    for cand in candidates {
        fingerprints.push(compute_candidate_fingerprint(
            repo,
            cand.id.clone(),
            &cand.base_rev,
            &cand.head_rev,
        )?);
    }

    Ok(cluster_fingerprints(&fingerprints, type3_threshold))
}

/// Pure in-memory clustering over precomputed [`CandidateFingerprint`]s.
///
/// Useful when callers have already computed fingerprints per candidate (or want
/// deterministic ordering without re-reading Git objects).
pub fn cluster_fingerprints(
    fingerprints: &[CandidateFingerprint],
    type3_threshold: f64,
) -> DedupReport {
    struct StageGroup {
        patch_id: String,
        member_ids: Vec<String>,
        match_kind: DedupMatchKind,
        ast_fp: Option<DiffFingerprint>,
    }

    // Stage 1: canonical `git patch-id --stable` grouping (skip empty diffs).
    let mut patch_groups: BTreeMap<String, Vec<&CandidateFingerprint>> = BTreeMap::new();
    for fp in fingerprints {
        if fp.is_empty_diff || fp.patch_id.is_empty() || fp.patch_id == "empty" {
            continue;
        }
        patch_groups
            .entry(fp.patch_id.clone())
            .or_default()
            .push(fp);
    }

    let mut stage1: Vec<StageGroup> = Vec::with_capacity(patch_groups.len());
    for (patch_id, members) in patch_groups {
        let ast_fp = members.iter().find_map(|m| m.ast.clone());
        let member_ids: Vec<String> = members.iter().map(|m| m.id.clone()).collect();
        stage1.push(StageGroup {
            patch_id,
            member_ids,
            match_kind: DedupMatchKind::PatchId,
            ast_fp,
        });
    }
    stage1.sort_by(|a, b| a.member_ids[0].cmp(&b.member_ids[0]));

    // Stage 2a: merge deterministic Type-1 exact AST matches with equal `non_ast_digest`.
    let mut merged: Vec<StageGroup> = Vec::with_capacity(stage1.len());
    let mut type1_index: HashMap<(String, String), usize> = HashMap::new();
    for group in stage1 {
        let type1_key = group
            .ast_fp
            .as_ref()
            .and_then(deterministic_type1_key)
            .map(|(t1, na)| (t1.to_string(), na.to_string()));
        if let Some(key) = type1_key {
            if let Some(&existing_idx) = type1_index.get(&key) {
                merged[existing_idx].member_ids.extend(group.member_ids);
                merged[existing_idx].match_kind = DedupMatchKind::Type1Exact;
                continue;
            }
            let idx = merged.len();
            type1_index.insert(key, idx);
        }
        merged.push(group);
    }

    let mut deterministic_clusters: Vec<DedupCluster> = Vec::new();
    for group in &merged {
        if group.member_ids.len() < 2 {
            continue;
        }
        let fingerprint_hash = match group.match_kind {
            DedupMatchKind::Type1Exact => group.ast_fp.as_ref().map(|fp| fp.type1_hash.clone()),
            _ => None,
        };
        deterministic_clusters.push(DedupCluster {
            match_kind: group.match_kind,
            deterministic: true,
            similarity: 1.0,
            canonical_id: group.member_ids[0].clone(),
            member_ids: group.member_ids.clone(),
            patch_id: Some(group.patch_id.clone()),
            fingerprint_hash,
        });
    }

    // Stage 2b: identify strictly advisory Type-2 structural and Type-3 near-clone pairs.
    let mut advisory_clusters: Vec<DedupCluster> = Vec::new();
    let mut seen_pairs: BTreeSet<(String, String)> = BTreeSet::new();
    for i in 0..merged.len() {
        let Some(ref fp_a) = merged[i].ast_fp else {
            continue;
        };
        let canon_a = &merged[i].member_ids[0];
        for other in &merged[(i + 1)..] {
            let Some(ref fp_b) = other.ast_fp else {
                continue;
            };
            let canon_b = &other.member_ids[0];
            let pair = if canon_a <= canon_b {
                (canon_a.clone(), canon_b.clone())
            } else {
                (canon_b.clone(), canon_a.clone())
            };
            if !seen_pairs.insert(pair.clone()) {
                continue;
            }
            let cmp = compare_diff_fingerprints(fp_a, fp_b, type3_threshold);
            match cmp.kind {
                AstMatchKind::Type2Structural => {
                    advisory_clusters.push(DedupCluster {
                        match_kind: DedupMatchKind::Type2Structural,
                        deterministic: false,
                        similarity: 1.0,
                        canonical_id: pair.0.clone(),
                        member_ids: vec![pair.0, pair.1],
                        patch_id: None,
                        fingerprint_hash: Some(fp_a.type2_hash.clone()),
                    });
                }
                AstMatchKind::Type3NearClone => {
                    advisory_clusters.push(DedupCluster {
                        match_kind: DedupMatchKind::Type3NearClone,
                        deterministic: false,
                        similarity: cmp.similarity,
                        canonical_id: pair.0.clone(),
                        member_ids: vec![pair.0, pair.1],
                        patch_id: None,
                        fingerprint_hash: (!fp_a.type2_hash.is_empty())
                            .then(|| fp_a.type2_hash.clone()),
                    });
                }
                AstMatchKind::None | AstMatchKind::Type1Exact => {}
            }
        }
    }

    DedupReport {
        deterministic_clusters,
        advisory_clusters,
    }
}

#[derive(Debug, Clone)]
struct Type1DeltaHunk {
    scope: String,
    deleted: Vec<LexToken>,
    inserted: Vec<LexToken>,
}

#[derive(Debug, Clone)]
struct Type1FileEntry {
    path: String,
    status: String,
    hunks: Vec<Type1DeltaHunk>,
}

#[derive(Debug, Clone)]
struct ExtractedFile {
    tokens: Vec<LexToken>,
    scopes: Vec<String>,
    symbols: BTreeMap<String, ExtractedSymbolSig>,
}

#[derive(Debug, Clone)]
struct ExtractedSymbolSig {
    kind: &'static str,
    declaration_hash: u64,
    body: Option<BodySignature>,
    source_sha256: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ChangeKind {
    Added = 0,
    Modified = 1,
    Removed = 2,
}

#[derive(Debug, Clone)]
struct ChangedSymbol {
    path: String,
    name: String,
    kind: &'static str,
    change_kind: ChangeKind,
    before_body: Option<BodySignature>,
    after_body: Option<BodySignature>,
}

/// Compute Jaccard similarity between two 32-lane MinHash sketches.
pub fn sketch_jaccard(a: &[u32; SHINGLE_SKETCH_LEN], b: &[u32; SHINGLE_SKETCH_LEN]) -> f64 {
    let mut matches = 0usize;
    let mut active = 0usize;
    for i in 0..SHINGLE_SKETCH_LEN {
        if a[i] == u32::MAX && b[i] == u32::MAX {
            continue;
        }
        active += 1;
        if a[i] == b[i] {
            matches += 1;
        }
    }
    if active == 0 {
        0.0
    } else {
        matches as f64 / active as f64
    }
}

/// Compare two [`DiffFingerprint`]s and classify the strongest AST relationship.
pub fn compare_diff_fingerprints(
    a: &DiffFingerprint,
    b: &DiffFingerprint,
    type3_threshold: f64,
) -> AstMatchResult {
    let non_ast_match = a.non_ast_digest == b.non_ast_digest;

    if a.complete
        && b.complete
        && !a.type1_hash.is_empty()
        && a.type1_hash == b.type1_hash
        && non_ast_match
    {
        return AstMatchResult {
            kind: AstMatchKind::Type1Exact,
            similarity: 1.0,
            non_ast_match: true,
        };
    }

    if !a.type2_hash.is_empty() && a.type2_hash == b.type2_hash {
        return AstMatchResult {
            kind: AstMatchKind::Type2Structural,
            similarity: 1.0,
            non_ast_match,
        };
    }

    if let (Some(sa), Some(sb)) = (a.sketch.as_ref(), b.sketch.as_ref()) {
        let sim = sketch_jaccard(sa, sb);
        if sim >= type3_threshold {
            return AstMatchResult {
                kind: AstMatchKind::Type3NearClone,
                similarity: sim,
                non_ast_match,
            };
        }
    }

    AstMatchResult {
        kind: AstMatchKind::None,
        similarity: 0.0,
        non_ast_match,
    }
}

/// Compute a deterministic, delta-scoped AST [`DiffFingerprint`] for
/// `<base_rev>..<head_rev>` strictly against local Git objects.
pub fn compute_diff_fingerprint(
    repo: &Path,
    base_rev: &str,
    head_rev: &str,
) -> Result<DiffFingerprint, CommandError> {
    let base_sha = rev_parse_local(repo, base_rev)?;
    let head_sha = rev_parse_local(repo, head_rev)?;

    let objects = LocalObjects::open(repo);
    let entries = objects.changed_files(&base_sha, &head_sha)?;
    let mut type1_files: Vec<Type1FileEntry> = Vec::new();
    let mut changed_symbols: Vec<ChangedSymbol> = Vec::new();
    let mut non_ast_files: Vec<(String, String, String)> = Vec::new();
    let mut complete = true;

    for entry in entries {
        let ChangedFile {
            path,
            status,
            before,
            after,
        } = entry;
        if is_tool_state_path(&path) {
            continue;
        }
        if status == "deleted" {
            non_ast_files.push((path, status, "deleted".to_string()));
            continue;
        }
        let before_bytes = if status == "added" {
            None
        } else {
            objects.blob(before, &base_sha, &path)
        };
        let Some(after_bytes) = objects.blob(after, &head_sha, &path) else {
            complete = false;
            non_ast_files.push((path, status, "unreadable".to_string()));
            continue;
        };

        if after_bytes.contains(&0) || !is_ast_code_path(&path) {
            non_ast_files.push((path, status, sha256_hex(&after_bytes)));
            continue;
        }
        let Ok(after_src) = std::str::from_utf8(&after_bytes) else {
            non_ast_files.push((path, status, sha256_hex(&after_bytes)));
            continue;
        };

        let Some(after_file) = extract_file_for_path(&path, after_src) else {
            complete = false;
            non_ast_files.push((path, status, sha256_hex(&after_bytes)));
            continue;
        };

        let (before_tokens, before_scopes, before_syms) = if status == "added" {
            (Vec::new(), Vec::new(), BTreeMap::new())
        } else {
            let Some(ref b_raw) = before_bytes else {
                complete = false;
                non_ast_files.push((path, status, sha256_hex(&after_bytes)));
                continue;
            };
            if b_raw.contains(&0) {
                complete = false;
                non_ast_files.push((path, status, sha256_hex(&after_bytes)));
                continue;
            }
            let Ok(b_src) = std::str::from_utf8(b_raw) else {
                complete = false;
                non_ast_files.push((path, status, sha256_hex(&after_bytes)));
                continue;
            };
            let Some(before_file) = extract_file_for_path(&path, b_src) else {
                complete = false;
                non_ast_files.push((path, status, sha256_hex(&after_bytes)));
                continue;
            };
            (before_file.tokens, before_file.scopes, before_file.symbols)
        };

        let hunks = compute_token_delta_hunks(
            &before_tokens,
            &before_scopes,
            &after_file.tokens,
            &after_file.scopes,
        );

        type1_files.push(Type1FileEntry {
            path: path.clone(),
            status,
            hunks,
        });
        diff_symbol_maps(
            &path,
            &before_syms,
            &after_file.symbols,
            &mut changed_symbols,
        );
    }

    type1_files.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.status.cmp(&b.status)));
    changed_symbols.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.change_kind.cmp(&b.change_kind))
    });
    non_ast_files.sort();

    let mut type1_hasher = Sha256::new();
    type1_hasher.update(b"ast-diff-type1-v3\0");
    for entry in &type1_files {
        type1_hasher.update(b"file\0");
        type1_hasher.update(entry.path.as_bytes());
        type1_hasher.update(b"\0");
        type1_hasher.update(entry.status.as_bytes());
        type1_hasher.update(b"\0");
        for hunk in &entry.hunks {
            type1_hasher.update(b"hunk\0");
            type1_hasher.update(hunk.scope.as_bytes());
            type1_hasher.update(b"\0");
            type1_hasher.update(b"del\0");
            feed_tokens_sha256(&mut type1_hasher, &hunk.deleted);
            type1_hasher.update(b"ins\0");
            feed_tokens_sha256(&mut type1_hasher, &hunk.inserted);
        }
    }

    let mut type2_hasher = Sha256::new();
    type2_hasher.update(b"ast-diff-type2-v1\0");
    let mut non_ast_hasher = Sha256::new();
    non_ast_hasher.update(b"ast-diff-non-ast-v1\0");

    let mut sketch: Option<[u32; SHINGLE_SKETCH_LEN]> = None;
    let mut signed_body_count = 0usize;

    for sym in &changed_symbols {
        let active_body = sym.after_body.or(sym.before_body);
        if let Some(body) = active_body {
            if body.nodes >= MIN_SIGNATURE_NODES {
                signed_body_count += 1;
                if let Some(s) = body.sketch {
                    fold_sketch(&mut sketch, s);
                }
            }
        }
    }

    let mut type2_entries: Vec<(&str, &str, u8, u64, u64)> = changed_symbols
        .iter()
        .filter_map(|sym| {
            let b_struct = sym
                .before_body
                .filter(|b| b.nodes >= MIN_SIGNATURE_NODES)
                .map(|b| b.structural)
                .unwrap_or(0);
            let a_struct = sym
                .after_body
                .filter(|b| b.nodes >= MIN_SIGNATURE_NODES)
                .map(|b| b.structural)
                .unwrap_or(0);
            if b_struct == 0 && a_struct == 0 {
                return None;
            }
            Some((
                sym.path.as_str(),
                sym.kind,
                sym.change_kind as u8,
                b_struct,
                a_struct,
            ))
        })
        .collect();
    type2_entries.sort();
    for (path, kind, ck, b_struct, a_struct) in type2_entries {
        type2_hasher.update(b"t2\0");
        type2_hasher.update(path.as_bytes());
        type2_hasher.update(b"\0");
        type2_hasher.update(kind.as_bytes());
        type2_hasher.update(b"\0");
        type2_hasher.update([ck]);
        type2_hasher.update(b_struct.to_le_bytes());
        type2_hasher.update(a_struct.to_le_bytes());
    }

    for (path, status, digest) in &non_ast_files {
        non_ast_hasher.update(b"file\0");
        non_ast_hasher.update(path.as_bytes());
        non_ast_hasher.update(b"\0");
        non_ast_hasher.update(status.as_bytes());
        non_ast_hasher.update(b"\0");
        non_ast_hasher.update(digest.as_bytes());
        non_ast_hasher.update(b"\0");
    }

    let type1_hash = if type1_files.is_empty() {
        String::new()
    } else {
        hex_encode(&type1_hasher.finalize())
    };
    let type2_hash = if signed_body_count == 0 {
        String::new()
    } else {
        hex_encode(&type2_hasher.finalize())
    };
    let non_ast_digest = hex_encode(&non_ast_hasher.finalize());

    Ok(DiffFingerprint {
        base_sha,
        head_sha,
        type1_hash,
        type2_hash,
        non_ast_digest,
        sketch,
        signed_body_count,
        symbol_count: changed_symbols.len(),
        complete,
    })
}

/// Computes canonical delta hunks between `before` and `after` comment-stripped
/// token streams, tagging each hunk with its enclosing top-level symbol scope.
///
/// Unchanged tokens (including unchanged symbols that drifted between base
/// commits) produce zero hunks, while edits inside distinct symbols receive
/// distinct scope tags so they never collide.
fn compute_token_delta_hunks(
    before: &[LexToken],
    before_scopes: &[String],
    after: &[LexToken],
    after_scopes: &[String],
) -> Vec<Type1DeltaHunk> {
    if before.is_empty() && after.is_empty() {
        return Vec::new();
    }
    if before.is_empty() {
        return vec![Type1DeltaHunk {
            scope: "<added>".to_string(),
            deleted: Vec::new(),
            inserted: after.to_vec(),
        }];
    }
    if after.is_empty() {
        return vec![Type1DeltaHunk {
            scope: "<deleted>".to_string(),
            deleted: before.to_vec(),
            inserted: Vec::new(),
        }];
    }

    // Trim common prefix and suffix in O(N) before running Myers diff on the middle.
    let mut prefix = 0usize;
    let min_len = before.len().min(after.len());
    while prefix < min_len && before[prefix] == after[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < (before.len() - prefix)
        && suffix < (after.len() - prefix)
        && before[before.len() - 1 - suffix] == after[after.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let a_slice = &before[prefix..before.len() - suffix];
    let b_slice = &after[prefix..after.len() - suffix];
    if a_slice.is_empty() && b_slice.is_empty() {
        return Vec::new();
    }

    let ops = myers_diff_ops(a_slice, b_slice);
    let mut hunks = Vec::new();
    let mut cur_del: Vec<LexToken> = Vec::new();
    let mut cur_ins: Vec<LexToken> = Vec::new();
    let mut cur_scope: Option<String> = None;

    let mut a_idx = prefix;
    let mut b_idx = prefix;

    let flush = |hunks: &mut Vec<Type1DeltaHunk>,
                 cur_del: &mut Vec<LexToken>,
                 cur_ins: &mut Vec<LexToken>,
                 cur_scope: &mut Option<String>| {
        if !cur_del.is_empty() || !cur_ins.is_empty() {
            hunks.push(Type1DeltaHunk {
                scope: cur_scope.take().unwrap_or_else(|| "<top>".to_string()),
                deleted: std::mem::take(cur_del),
                inserted: std::mem::take(cur_ins),
            });
        }
    };

    for op in ops {
        match op {
            DiffOp::Equal => {
                flush(&mut hunks, &mut cur_del, &mut cur_ins, &mut cur_scope);
                a_idx += 1;
                b_idx += 1;
            }
            DiffOp::Delete => {
                if cur_scope.is_none() {
                    cur_scope = before_scopes.get(a_idx).cloned();
                }
                cur_del.push(before[a_idx].clone());
                a_idx += 1;
            }
            DiffOp::Insert => {
                if cur_scope.is_none() {
                    cur_scope = after_scopes.get(b_idx).cloned();
                }
                cur_ins.push(after[b_idx].clone());
                b_idx += 1;
            }
        }
    }
    flush(&mut hunks, &mut cur_del, &mut cur_ins, &mut cur_scope);
    hunks
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiffOp {
    Equal,
    Delete,
    Insert,
}

/// Myers O((N+M)D) minimal edit script over token slices, bounded by
/// [`MAX_MYERS_EDIT_DISTANCE`] so pathological diffs fall back cleanly to a
/// single replace hunk.
fn myers_diff_ops(a: &[LexToken], b: &[LexToken]) -> Vec<DiffOp> {
    let n = a.len();
    let m = b.len();
    if n == 0 {
        return vec![DiffOp::Insert; m];
    }
    if m == 0 {
        return vec![DiffOp::Delete; n];
    }

    let max_d = (n + m).min(MAX_MYERS_EDIT_DISTANCE);
    let offset = max_d as isize;
    let v_len = 2 * max_d + 1;
    let mut v = vec![0usize; v_len];
    let mut trace: Vec<Vec<usize>> = Vec::new();

    for d in 0..=max_d {
        trace.push(v.clone());
        let d_i = d as isize;
        let mut k = -d_i;
        while k <= d_i {
            let idx = (k + offset) as usize;
            let mut x = if k == -d_i || (k != d_i && v[idx - 1] < v[idx + 1]) {
                v[idx + 1]
            } else {
                v[idx - 1] + 1
            };
            let mut y = (x as isize - k) as usize;
            while x < n && y < m && a[x] == b[y] {
                x += 1;
                y += 1;
            }
            v[idx] = x;
            if x >= n && y >= m {
                return backtrack_myers(&trace, n, m, offset);
            }
            k += 2;
        }
    }

    // Fallback when edit distance exceeds MAX_MYERS_EDIT_DISTANCE: single replace hunk.
    let mut ops = Vec::with_capacity(n + m);
    ops.resize(n, DiffOp::Delete);
    ops.resize(n + m, DiffOp::Insert);
    ops
}

fn backtrack_myers(trace: &[Vec<usize>], mut x: usize, mut y: usize, offset: isize) -> Vec<DiffOp> {
    let mut ops = Vec::new();
    for d in (1..trace.len()).rev() {
        let v = &trace[d];
        let k = x as isize - y as isize;
        let d_i = d as isize;
        let idx = (k + offset) as usize;
        let prev_k = if k == -d_i || (k != d_i && v[idx - 1] < v[idx + 1]) {
            k + 1
        } else {
            k - 1
        };
        let prev_x = v[(prev_k + offset) as usize];
        let prev_y = (prev_x as isize - prev_k) as usize;

        while x > prev_x && y > prev_y {
            ops.push(DiffOp::Equal);
            x -= 1;
            y -= 1;
        }
        if x == prev_x {
            ops.push(DiffOp::Insert);
        } else {
            ops.push(DiffOp::Delete);
        }
        x = prev_x;
        y = prev_y;
    }
    while x > 0 && y > 0 {
        ops.push(DiffOp::Equal);
        x -= 1;
        y -= 1;
    }
    ops.reverse();
    ops
}

/// Assigns each token its enclosing top-level symbol scope (`<top>` for
/// top-level imports, attributes, constants, etc., or the symbol name for
/// tokens inside a top-level function/class/struct/impl/enum/trait body).
fn compute_token_scopes(tokens: &[LexToken], indent_sensitive: bool) -> Vec<String> {
    let mut scopes = vec!["<top>".to_string(); tokens.len()];
    if indent_sensitive {
        let mut indent_depth = 0usize;
        let mut active_scope: Option<String> = None;
        let mut i = 0usize;
        while i < tokens.len() {
            if tokens[i].kind == TokenKind::Layout {
                match tokens[i].text.as_str() {
                    "INDENT" => indent_depth += 1,
                    "DEDENT" => {
                        indent_depth = indent_depth.saturating_sub(1);
                        if indent_depth == 0 {
                            active_scope = None;
                        }
                    }
                    _ => {}
                }
                if let Some(ref name) = active_scope {
                    scopes[i] = name.clone();
                }
                i += 1;
                continue;
            }
            if indent_depth == 0
                && tokens[i].kind == TokenKind::Keyword
                && (tokens[i].text == "def" || tokens[i].text == "class")
            {
                if let Some(next) = tokens.get(i + 1) {
                    if next.kind == TokenKind::Ident {
                        active_scope = Some(next.text.clone());
                    }
                }
            }
            if let Some(ref name) = active_scope {
                scopes[i] = name.clone();
            }
            i += 1;
        }
        return scopes;
    }

    // Brace-delimited languages.
    let mut brace_depth = 0usize;
    let mut active_scope: Option<String> = None;
    let mut pending_scope: Option<String> = None;
    let mut i = 0usize;
    while i < tokens.len() {
        let tok = &tokens[i];
        if brace_depth == 0 {
            if tok.kind == TokenKind::Keyword
                && matches!(
                    tok.text.as_str(),
                    "fn" | "func"
                        | "function"
                        | "class"
                        | "struct"
                        | "enum"
                        | "trait"
                        | "impl"
                        | "interface"
                        | "mod"
                )
            {
                // Look ahead for the symbol identifier before `{` or `;`.
                let mut j = i + 1;
                while j < tokens.len() && tokens[j].text != "{" && tokens[j].text != ";" {
                    if tokens[j].kind == TokenKind::Ident {
                        pending_scope = Some(tokens[j].text.clone());
                        break;
                    }
                    j += 1;
                }
            } else if tok.text == ";" {
                pending_scope = None;
            }
        }

        if tok.text == "{" {
            if brace_depth == 0 {
                active_scope = pending_scope.take();
            }
            brace_depth += 1;
            if let Some(ref name) = active_scope {
                scopes[i] = name.clone();
            }
        } else if tok.text == "}" {
            if let Some(ref name) = active_scope {
                scopes[i] = name.clone();
            }
            brace_depth = brace_depth.saturating_sub(1);
            if brace_depth == 0 {
                active_scope = None;
            }
        } else if brace_depth > 0 {
            if let Some(ref name) = active_scope {
                scopes[i] = name.clone();
            }
        }
        i += 1;
    }
    scopes
}

fn diff_symbol_maps(
    path: &str,
    before: &BTreeMap<String, ExtractedSymbolSig>,
    after: &BTreeMap<String, ExtractedSymbolSig>,
    out: &mut Vec<ChangedSymbol>,
) {
    for (name, after_sym) in after {
        match before.get(name) {
            None => {
                out.push(ChangedSymbol {
                    path: path.to_string(),
                    name: name.clone(),
                    kind: after_sym.kind,
                    change_kind: ChangeKind::Added,
                    before_body: None,
                    after_body: after_sym.body,
                });
            }
            Some(before_sym) => {
                let decl_changed = before_sym.declaration_hash != after_sym.declaration_hash;
                let body_changed = match (before_sym.body, after_sym.body) {
                    (Some(b), Some(a)) => b.exact != a.exact,
                    (None, None) => before_sym.source_sha256 != after_sym.source_sha256,
                    _ => true,
                };
                if decl_changed || body_changed {
                    out.push(ChangedSymbol {
                        path: path.to_string(),
                        name: name.clone(),
                        kind: after_sym.kind,
                        change_kind: ChangeKind::Modified,
                        before_body: before_sym.body,
                        after_body: after_sym.body,
                    });
                }
            }
        }
    }
    for (name, before_sym) in before {
        if !after.contains_key(name) {
            out.push(ChangedSymbol {
                path: path.to_string(),
                name: name.clone(),
                kind: before_sym.kind,
                change_kind: ChangeKind::Removed,
                before_body: before_sym.body,
                after_body: None,
            });
        }
    }
}

fn is_tool_state_path(path: &str) -> bool {
    path == ".devmap"
        || path.starts_with(".devmap/")
        || path == ".devcouncil"
        || path.starts_with(".devcouncil/")
        || path == ".waylode"
        || path.starts_with(".waylode/")
}

/// Code languages eligible for AST symbol extraction (excludes config/doc files
/// like `.md`, `.json`, `.yaml`, `.toml` which belong in `non_ast_digest`).
fn is_ast_code_path(path: &str) -> bool {
    if !devmap_extract::is_indexable_source(path) {
        return false;
    }
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    matches!(
        ext.as_deref(),
        Some(
            "rs" | "go"
                | "js"
                | "jsx"
                | "mjs"
                | "cjs"
                | "ts"
                | "tsx"
                | "mts"
                | "cts"
                | "py"
                | "c"
                | "h"
                | "cc"
                | "cpp"
                | "cxx"
                | "hpp"
                | "java"
                | "kt"
                | "kts"
                | "swift"
                | "cs"
                | "rb"
                | "php"
                | "scala"
                | "zig"
        )
    )
}

fn is_js_family(path: &str) -> bool {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    matches!(ext.as_deref(), Some("js" | "jsx" | "mjs" | "cjs"))
}

#[derive(Debug, Clone, Copy)]
struct LexOptions {
    hash_comments: bool,
    indent_sensitive: bool,
    rust_syntax: bool,
    go_raw_strings: bool,
}

fn lex_options_for_path(path: &str) -> LexOptions {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    let hash_comments = matches!(ext.as_deref(), Some("py" | "rb"));
    LexOptions {
        hash_comments,
        indent_sensitive: hash_comments,
        rust_syntax: matches!(ext.as_deref(), Some("rs")),
        go_raw_strings: matches!(ext.as_deref(), Some("go")),
    }
}

/// Extract both the complete comment-stripped Type-1 token stream (with scope
/// annotations) and advisory per-symbol signatures (for Type-2/Type-3 only).
/// Fails closed (`None`) on JS tree-sitter parse errors or lexical errors
/// (unclosed strings/comments, inconsistent indentation).
fn extract_file_for_path(path: &str, src: &str) -> Option<ExtractedFile> {
    if is_js_family(path) {
        let tree = parse_js_treesitter(src)?;
        let full_tokens = collect_ts_tokens(tree.root_node(), src.as_bytes());
        let scopes = compute_token_scopes(&full_tokens, false);
        let symbols = extract_js_treesitter(&tree, src);
        return Some(ExtractedFile {
            tokens: full_tokens,
            scopes,
            symbols,
        });
    }

    let opts = lex_options_for_path(path);
    let full_tokens = lex_tokens_checked(src, opts)?;
    let scopes = compute_token_scopes(&full_tokens, opts.indent_sensitive);
    let sym_tokens: Vec<LexToken> = full_tokens
        .iter()
        .filter(|t| t.kind != TokenKind::Layout)
        .cloned()
        .collect();
    let symbols = extract_lexical_symbols(&sym_tokens, opts.hash_comments);
    Some(ExtractedFile {
        tokens: full_tokens,
        scopes,
        symbols,
    })
}

fn parse_js_treesitter(src: &str) -> Option<tree_sitter::Tree> {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_javascript::LANGUAGE.into())
        .ok()?;
    let tree = parser.parse(src, None)?;
    if tree.root_node().has_error() {
        return None;
    }
    Some(tree)
}

/// Advisory-only JS symbol extractor for Type-2 structural signatures and
/// Type-3 MinHash near-clone sketches. Not used for `type1_hash`.
fn extract_js_treesitter(
    tree: &tree_sitter::Tree,
    src: &str,
) -> BTreeMap<String, ExtractedSymbolSig> {
    let root = tree.root_node();
    let mut out = BTreeMap::new();
    let mut stack = vec![root];
    let mut seen_names: BTreeSet<String> = BTreeSet::new();
    while let Some(node) = stack.pop() {
        let kind = node.kind();
        if matches!(
            kind,
            "function_declaration" | "method_definition" | "class_declaration"
        ) {
            let name = node
                .child_by_field_name("name")
                .and_then(|n| n.utf8_text(src.as_bytes()).ok())
                .unwrap_or("anonymous")
                .to_string();
            let unique_name = if seen_names.insert(name.clone()) {
                name
            } else {
                format!("{name}@{}", node.start_byte())
            };
            let body_node = node.child_by_field_name("body").unwrap_or(node);
            let decl_slice = &src[node.start_byte()..body_node.start_byte()];
            let decl_tokens = lex_tokens_checked(
                decl_slice,
                LexOptions {
                    hash_comments: false,
                    indent_sensitive: false,
                    rust_syntax: false,
                    go_raw_strings: false,
                },
            )
            .unwrap_or_default();
            let declaration_hash = hash_tokens_exact(&decl_tokens);
            let body_tokens = collect_ts_tokens(body_node, src.as_bytes());
            let body = build_body_signature(&body_tokens);
            let source_sha256 = sha256_hex(
                src.as_bytes()
                    .get(node.start_byte()..node.end_byte())
                    .unwrap_or_default(),
            );
            out.insert(
                unique_name.clone(),
                ExtractedSymbolSig {
                    kind: if kind == "class_declaration" {
                        "Class"
                    } else {
                        "Function"
                    },
                    declaration_hash,
                    body,
                    source_sha256,
                },
            );
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            stack.push(child);
        }
    }
    if out.is_empty() {
        // File-level fallback so top-level JS statements still contribute advisory signatures.
        let tokens = collect_ts_tokens(root, src.as_bytes());
        let body = build_body_signature(&tokens);
        out.insert(
            "<module>".to_string(),
            ExtractedSymbolSig {
                kind: "Module",
                declaration_hash: hash_tokens_exact(&tokens),
                body,
                source_sha256: sha256_hex(src.as_bytes()),
            },
        );
    }
    out
}

fn collect_ts_tokens<'a>(node: tree_sitter::Node<'a>, src: &'a [u8]) -> Vec<LexToken> {
    let mut tokens = Vec::new();
    let mut stack = vec![node];
    while let Some(cur) = stack.pop() {
        if cur.kind() == "comment" {
            continue;
        }
        if cur.child_count() == 0 {
            let text = cur.utf8_text(src).unwrap_or_default();
            let is_literal_fragment = matches!(
                cur.kind(),
                "string"
                    | "string_fragment"
                    | "template_string"
                    | "template_chars"
                    | "regex_pattern"
            );
            if text.is_empty() || (!is_literal_fragment && text.trim().is_empty()) {
                continue;
            }
            let kind = match cur.kind() {
                "identifier" | "property_identifier" | "shorthand_property_identifier" => {
                    TokenKind::Ident
                }
                "number" | "string" | "string_fragment" | "template_string" | "template_chars" => {
                    TokenKind::Literal
                }
                _ => TokenKind::PunctOrKeyword,
            };
            tokens.push(LexToken {
                kind,
                text: text.to_string(),
            });
        } else {
            let mut cursor = cur.walk();
            let children: Vec<_> = cur.children(&mut cursor).collect();
            for child in children.into_iter().rev() {
                stack.push(child);
            }
        }
    }
    tokens
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenKind {
    Keyword,
    Ident,
    Literal,
    PunctOrKeyword,
    Layout,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LexToken {
    kind: TokenKind,
    text: String,
}

/// Advisory-only comment-stripping, language-aware block symbol extractor for
/// brace-delimited (Rust, Go, TS, C/C++, Java, Swift, C#, Kotlin, Zig) and
/// indentation-delimited (Python, Ruby) languages. Used exclusively for
/// Type-2 structural signatures and Type-3 MinHash sketches.
fn extract_lexical_symbols(
    tokens: &[LexToken],
    hash_comments: bool,
) -> BTreeMap<String, ExtractedSymbolSig> {
    let mut out = BTreeMap::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();

    if hash_comments {
        // Indentation-based (Python/Ruby): split at `def` / `class` tokens.
        let mut i = 0usize;
        while i < tokens.len() {
            if tokens[i].kind == TokenKind::Keyword
                && (tokens[i].text == "def" || tokens[i].text == "class")
            {
                let sym_kind = if tokens[i].text == "class" {
                    "Class"
                } else {
                    "Function"
                };
                let name = tokens
                    .get(i + 1)
                    .map(|t| t.text.clone())
                    .unwrap_or_else(|| format!("anon_{i}"));
                let mut colon_idx = i + 1;
                while colon_idx < tokens.len() && tokens[colon_idx].text != ":" {
                    colon_idx += 1;
                }
                let mut end = (colon_idx + 1).min(tokens.len());
                while end < tokens.len()
                    && !(tokens[end].kind == TokenKind::Keyword
                        && (tokens[end].text == "def" || tokens[end].text == "class"))
                {
                    end += 1;
                }
                let decl_slice = &tokens[i..colon_idx.min(tokens.len())];
                let body_slice = if colon_idx + 1 < end {
                    &tokens[colon_idx + 1..end]
                } else {
                    &tokens[i..end]
                };
                let unique_name = if seen.insert(name.clone()) {
                    name
                } else {
                    format!("{name}@{i}")
                };
                let decl_hash = hash_tokens_exact(decl_slice);
                let body = build_body_signature(body_slice);
                let src_hash = hash_tokens_sha256(&tokens[i..end]);
                out.insert(
                    unique_name.clone(),
                    ExtractedSymbolSig {
                        kind: sym_kind,
                        declaration_hash: decl_hash,
                        body,
                        source_sha256: src_hash,
                    },
                );
                i = end;
                continue;
            }
            i += 1;
        }
    } else {
        // Brace-delimited languages: match `fn` / `func` / `function` / `def` / `struct` / `class`.
        let mut i = 0usize;
        while i < tokens.len() {
            let is_decl_kw = tokens[i].kind == TokenKind::Keyword
                && matches!(
                    tokens[i].text.as_str(),
                    "fn" | "func" | "function" | "class" | "struct" | "impl"
                );
            if is_decl_kw {
                let sym_kind = match tokens[i].text.as_str() {
                    "class" | "struct" | "impl" => "Type",
                    _ => "Function",
                };
                // Walk forward to find symbol name and opening `{`.
                let mut name = format!("anon_{i}");
                let mut j = i + 1;
                let mut found_name = false;
                while j < tokens.len() && tokens[j].text != "{" && tokens[j].text != ";" {
                    if !found_name && tokens[j].kind == TokenKind::Ident {
                        name = tokens[j].text.clone();
                        found_name = true;
                    }
                    j += 1;
                }
                if j < tokens.len() && tokens[j].text == "{" {
                    let mut depth = 0usize;
                    let mut end = j;
                    while end < tokens.len() {
                        if tokens[end].text == "{" {
                            depth += 1;
                        } else if tokens[end].text == "}" {
                            depth = depth.saturating_sub(1);
                            if depth == 0 {
                                end += 1;
                                break;
                            }
                        }
                        end += 1;
                    }
                    let decl_slice = &tokens[i..j];
                    let body_slice = &tokens[j..end];
                    let unique_name = if seen.insert(name.clone()) {
                        name
                    } else {
                        format!("{name}@{i}")
                    };
                    let decl_hash = hash_tokens_exact(decl_slice);
                    let body = build_body_signature(body_slice);
                    let src_hash = hash_tokens_sha256(&tokens[i..end]);
                    out.insert(
                        unique_name.clone(),
                        ExtractedSymbolSig {
                            kind: sym_kind,
                            declaration_hash: decl_hash,
                            body,
                            source_sha256: src_hash,
                        },
                    );
                    i = end;
                    continue;
                }
            }
            i += 1;
        }
    }

    if out.is_empty() {
        let body = build_body_signature(tokens);
        out.insert(
            "<module>".to_string(),
            ExtractedSymbolSig {
                kind: "Module",
                declaration_hash: hash_tokens_exact(tokens),
                body,
                source_sha256: hash_tokens_sha256(tokens),
            },
        );
    }

    out
}

/// Lexes a full source file into comment-stripped tokens.
/// Returns `None` (fail closed) on unclosed strings, unclosed block comments,
/// or inconsistent indentation in indentation-sensitive languages.
fn lex_tokens_checked(src: &str, opts: LexOptions) -> Option<Vec<LexToken>> {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut tokens = Vec::new();

    // Indentation-sensitive state (used when `opts.indent_sensitive` is true).
    let mut at_line_start = true;
    let mut line_has_tokens = false;
    let mut paren_depth = 0usize;
    let mut indent_stack: Vec<usize> = vec![0];
    let mut indent_char: Option<u8> = None;

    while i < len {
        // Handle leading indentation on logical lines for indentation-sensitive languages.
        if opts.indent_sensitive && at_line_start && paren_depth == 0 {
            let mut width = 0usize;
            let mut has_space = false;
            let mut has_tab = false;
            while i < len && (bytes[i] == b' ' || bytes[i] == b'\t') {
                if bytes[i] == b' ' {
                    has_space = true;
                } else {
                    has_tab = true;
                }
                width += 1;
                i += 1;
            }
            if i >= len {
                break;
            }
            // Blank line or comment-only line: ignore its indentation completely.
            if bytes[i] == b'\r' || bytes[i] == b'\n' {
                if bytes[i] == b'\r' && i + 1 < len && bytes[i + 1] == b'\n' {
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }
            if opts.hash_comments && bytes[i] == b'#' {
                i += 1;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
                if i < len && bytes[i] == b'\n' {
                    i += 1;
                }
                continue;
            }
            if has_space && has_tab {
                return None;
            }
            if width > 0 {
                let cur_char = if has_tab { b'\t' } else { b' ' };
                match indent_char {
                    Some(prev) if prev != cur_char => return None,
                    None => indent_char = Some(cur_char),
                    _ => {}
                }
            }
            let top = *indent_stack.last().unwrap_or(&0);
            if width > top {
                indent_stack.push(width);
                tokens.push(LexToken {
                    kind: TokenKind::Layout,
                    text: "INDENT".to_string(),
                });
            } else if width < top {
                while let Some(&level) = indent_stack.last() {
                    if level > width {
                        indent_stack.pop();
                        tokens.push(LexToken {
                            kind: TokenKind::Layout,
                            text: "DEDENT".to_string(),
                        });
                    } else {
                        break;
                    }
                }
                if *indent_stack.last().unwrap_or(&0) != width {
                    return None;
                }
            }
            at_line_start = false;
        }

        let b = bytes[i];

        // Explicit line continuation in indentation-sensitive languages: `\` followed by newline.
        if opts.indent_sensitive && b == b'\\' {
            if i + 1 < len && bytes[i + 1] == b'\n' {
                i += 2;
                continue;
            }
            if i + 2 < len && bytes[i + 1] == b'\r' && bytes[i + 2] == b'\n' {
                i += 3;
                continue;
            }
        }

        // Newlines in indentation-sensitive languages.
        if opts.indent_sensitive && (b == b'\n' || b == b'\r') {
            if b == b'\r' && i + 1 < len && bytes[i + 1] == b'\n' {
                i += 2;
            } else {
                i += 1;
            }
            if paren_depth == 0 {
                if line_has_tokens {
                    tokens.push(LexToken {
                        kind: TokenKind::Layout,
                        text: "NEWLINE".to_string(),
                    });
                    line_has_tokens = false;
                }
                at_line_start = true;
            }
            continue;
        }

        // Skip whitespace
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }

        // Line comments: `//` for C-style languages, `#` for Python/Ruby.
        if !opts.hash_comments && b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if opts.hash_comments && b == b'#' {
            i += 1;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }

        // Block comments: /* ... */ (C-style languages only; nested in Rust).
        if !opts.hash_comments && b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            let mut depth = 1usize;
            while i + 1 < len && depth > 0 {
                if opts.rust_syntax && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            if depth > 0 {
                return None;
            }
            continue;
        }

        // Rust raw string literals: r"...", r#"..."#, br#"..."#, cr#"..."#.
        if opts.rust_syntax {
            if let Some((end_idx, text)) = try_lex_rust_raw_string(bytes, i)? {
                tokens.push(LexToken {
                    kind: TokenKind::Literal,
                    text,
                });
                line_has_tokens = true;
                i = end_idx;
                continue;
            }
        }

        // Rust char literals vs lifetimes/labels (`'a'`, `'\n'`, `'a`, `'static`).
        if opts.rust_syntax && b == b'\'' {
            let (end_idx, token) = lex_rust_single_quote(src, bytes, i)?;
            tokens.push(token);
            line_has_tokens = true;
            i = end_idx;
            continue;
        }

        // Python/Ruby triple-quoted strings: """...""" or '''...'''
        if opts.hash_comments
            && (b == b'"' || b == b'\'')
            && i + 2 < len
            && bytes[i + 1] == b
            && bytes[i + 2] == b
        {
            let quote = b;
            let start = i;
            i += 3;
            let mut closed = false;
            while i < len {
                if bytes[i] == b'\\' {
                    if i + 1 < len {
                        i += 2;
                        continue;
                    }
                    return None;
                }
                if i + 2 < len
                    && bytes[i] == quote
                    && bytes[i + 1] == quote
                    && bytes[i + 2] == quote
                {
                    i += 3;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return None;
            }
            let text = String::from_utf8_lossy(&bytes[start..i]).into_owned();
            tokens.push(LexToken {
                kind: TokenKind::Literal,
                text,
            });
            line_has_tokens = true;
            continue;
        }

        // String / char / template literals
        if b == b'"' || b == b'\'' || b == b'`' {
            let quote = b;
            let allow_escape = !(opts.go_raw_strings && quote == b'`');
            let start = i;
            i += 1;
            let mut closed = false;
            while i < len {
                if allow_escape && bytes[i] == b'\\' {
                    if i + 1 < len {
                        i += 2;
                        continue;
                    }
                    return None;
                }
                if bytes[i] == quote {
                    i += 1;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return None;
            }
            let text = String::from_utf8_lossy(&bytes[start..i]).into_owned();
            tokens.push(LexToken {
                kind: TokenKind::Literal,
                text,
            });
            line_has_tokens = true;
            continue;
        }

        // Numeric literals
        if b.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < len
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'.')
            {
                i += 1;
            }
            let text = String::from_utf8_lossy(&bytes[start..i]).into_owned();
            tokens.push(LexToken {
                kind: TokenKind::Literal,
                text,
            });
            line_has_tokens = true;
            continue;
        }

        // Identifiers & keywords
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let text = String::from_utf8_lossy(&bytes[start..i]).into_owned();
            let kind = if is_keyword(&text) {
                TokenKind::Keyword
            } else {
                TokenKind::Ident
            };
            tokens.push(LexToken { kind, text });
            line_has_tokens = true;
            continue;
        }

        // Two-char operators
        if i + 1 < len {
            let pair = &bytes[i..i + 2];
            if matches!(
                pair,
                b"=="
                    | b"!="
                    | b"<="
                    | b">="
                    | b"&&"
                    | b"||"
                    | b"->"
                    | b"=>"
                    | b"::"
                    | b"+="
                    | b"-="
                    | b"*="
                    | b"/="
                    | b"//"
                    | b"**"
            ) {
                tokens.push(LexToken {
                    kind: TokenKind::PunctOrKeyword,
                    text: String::from_utf8_lossy(pair).into_owned(),
                });
                line_has_tokens = true;
                i += 2;
                continue;
            }
        }

        if opts.indent_sensitive {
            match b {
                b'(' | b'[' | b'{' => paren_depth += 1,
                b')' | b']' | b'}' => paren_depth = paren_depth.saturating_sub(1),
                _ => {}
            }
        }

        tokens.push(LexToken {
            kind: TokenKind::PunctOrKeyword,
            text: (b as char).to_string(),
        });
        line_has_tokens = true;
        i += 1;
    }

    if opts.indent_sensitive {
        if line_has_tokens {
            tokens.push(LexToken {
                kind: TokenKind::Layout,
                text: "NEWLINE".to_string(),
            });
        }
        while indent_stack.len() > 1 {
            indent_stack.pop();
            tokens.push(LexToken {
                kind: TokenKind::Layout,
                text: "DEDENT".to_string(),
            });
        }
    }

    Some(tokens)
}

fn try_lex_rust_raw_string(bytes: &[u8], start: usize) -> Option<Option<(usize, String)>> {
    let len = bytes.len();
    let r_pos = if bytes[start] == b'r' {
        start
    } else if (bytes[start] == b'b' || bytes[start] == b'c')
        && start + 1 < len
        && bytes[start + 1] == b'r'
    {
        start + 1
    } else {
        return Some(None);
    };

    let mut j = r_pos + 1;
    let mut hashes = 0usize;
    while j < len && bytes[j] == b'#' {
        hashes += 1;
        j += 1;
    }
    if j >= len || bytes[j] != b'"' {
        return Some(None);
    }
    j += 1;
    while j < len {
        if bytes[j] == b'"' {
            let mut matched = 0usize;
            while matched < hashes && j + 1 + matched < len && bytes[j + 1 + matched] == b'#' {
                matched += 1;
            }
            if matched == hashes {
                let end = j + 1 + hashes;
                let text = String::from_utf8_lossy(&bytes[start..end]).into_owned();
                return Some(Some((end, text)));
            }
        }
        j += 1;
    }
    // Unclosed raw string literal -> fail closed.
    None
}

fn lex_rust_single_quote(src: &str, bytes: &[u8], start: usize) -> Option<(usize, LexToken)> {
    let len = bytes.len();
    if start + 1 >= len {
        return None;
    }
    // Escaped char literal: '\n', '\'', '\x7f', '\u{10FFFF}'
    if bytes[start + 1] == b'\\' {
        let mut j = start + 2;
        if j < len {
            j += 1;
        }
        while j < len && bytes[j] != b'\'' && bytes[j] != b'\n' && bytes[j] != b'\r' {
            j += 1;
        }
        if j < len && bytes[j] == b'\'' {
            let end = j + 1;
            let text = String::from_utf8_lossy(&bytes[start..end]).into_owned();
            return Some((
                end,
                LexToken {
                    kind: TokenKind::Literal,
                    text,
                },
            ));
        }
        return None;
    }
    // Single-character literal: 'a', '0', '"', 'é'
    if let Some(ch) = src[start + 1..].chars().next() {
        let next_idx = start + 1 + ch.len_utf8();
        if ch != '\'' && ch != '\n' && ch != '\r' && next_idx < len && bytes[next_idx] == b'\'' {
            let end = next_idx + 1;
            let text = String::from_utf8_lossy(&bytes[start..end]).into_owned();
            return Some((
                end,
                LexToken {
                    kind: TokenKind::Literal,
                    text,
                },
            ));
        }
    }
    // Lifetime or loop label: 'a, 'static, '_
    if bytes[start + 1].is_ascii_alphabetic() || bytes[start + 1] == b'_' {
        let mut j = start + 2;
        while j < len && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
            j += 1;
        }
        let text = String::from_utf8_lossy(&bytes[start..j]).into_owned();
        return Some((
            j,
            LexToken {
                kind: TokenKind::Ident,
                text,
            },
        ));
    }
    None
}

fn is_keyword(s: &str) -> bool {
    matches!(
        s,
        "fn" | "func"
            | "function"
            | "def"
            | "class"
            | "struct"
            | "enum"
            | "trait"
            | "impl"
            | "interface"
            | "type"
            | "pub"
            | "public"
            | "private"
            | "protected"
            | "let"
            | "mut"
            | "const"
            | "var"
            | "val"
            | "if"
            | "else"
            | "elif"
            | "for"
            | "while"
            | "loop"
            | "match"
            | "switch"
            | "case"
            | "return"
            | "break"
            | "continue"
            | "in"
            | "as"
            | "async"
            | "await"
            | "try"
            | "catch"
            | "throw"
            | "true"
            | "false"
            | "null"
            | "nil"
            | "None"
            | "Some"
            | "Ok"
            | "Err"
            | "self"
            | "this"
            | "super"
            | "import"
            | "export"
            | "use"
            | "mod"
            | "package"
            | "where"
    )
}

fn build_body_signature(tokens: &[LexToken]) -> Option<BodySignature> {
    let nodes = tokens.len() as u32;
    if nodes < MIN_SIGNATURE_NODES {
        return None;
    }
    let exact = hash_tokens_exact(tokens);
    let structural = hash_tokens_structural(tokens);
    let sketch = compute_minhash_sketch(tokens);
    Some(BodySignature {
        exact,
        structural,
        nodes,
        sketch,
    })
}

fn hash_tokens_exact(tokens: &[LexToken]) -> u64 {
    let mut h = FNV_OFFSET_BASIS;
    for t in tokens {
        h = fnv1a_byte(h, t.kind as u8);
        h = fnv1a_bytes(h, t.text.as_bytes());
        h = fnv1a_byte(h, 0xff);
    }
    h
}

fn hash_tokens_structural(tokens: &[LexToken]) -> u64 {
    let mut h = FNV_OFFSET_BASIS;
    for t in tokens {
        h = fnv1a_byte(h, t.kind as u8);
        match t.kind {
            TokenKind::Ident => h = fnv1a_bytes(h, b"$ID"),
            TokenKind::Literal => h = fnv1a_bytes(h, b"$LIT"),
            TokenKind::Keyword | TokenKind::PunctOrKeyword | TokenKind::Layout => {
                h = fnv1a_bytes(h, t.text.as_bytes());
            }
        }
        h = fnv1a_byte(h, 0xff);
    }
    h
}

fn feed_tokens_sha256(hasher: &mut Sha256, tokens: &[LexToken]) {
    for t in tokens {
        hasher.update([t.kind as u8]);
        hasher.update(t.text.as_bytes());
        hasher.update(b"\0");
    }
}

fn hash_tokens_sha256(tokens: &[LexToken]) -> String {
    let mut hasher = Sha256::new();
    feed_tokens_sha256(&mut hasher, tokens);
    hex_encode(&hasher.finalize())
}

fn compute_minhash_sketch(tokens: &[LexToken]) -> Option<[u32; SHINGLE_SKETCH_LEN]> {
    if tokens.len() < SHINGLE_WINDOW {
        return None;
    }
    let mut mins = [u32::MAX; SHINGLE_SKETCH_LEN];
    for window in tokens.windows(SHINGLE_WINDOW) {
        let base_hash = hash_tokens_structural(window);
        for (lane, slot) in mins.iter_mut().enumerate() {
            let lane_hash = (splitmix64(
                base_hash ^ ((lane as u64 + 1).wrapping_mul(0x9e3779b97f4a7c15)),
            ) >> 32) as u32;
            if lane_hash < *slot {
                *slot = lane_hash;
            }
        }
    }
    Some(mins)
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e3779b97f4a7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
    x ^ (x >> 31)
}

fn fold_sketch(acc: &mut Option<[u32; SHINGLE_SKETCH_LEN]>, incoming: [u32; SHINGLE_SKETCH_LEN]) {
    match acc {
        None => *acc = Some(incoming),
        Some(existing) => {
            for (slot, val) in existing.iter_mut().zip(incoming.iter()) {
                if *val < *slot {
                    *slot = *val;
                }
            }
        }
    }
}

fn fnv1a_byte(h: u64, b: u8) -> u64 {
    (h ^ b as u64).wrapping_mul(FNV_PRIME)
}

fn fnv1a_bytes(mut h: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        h = fnv1a_byte(h, b);
    }
    h
}

fn rev_parse_local(repo: &Path, rev: &str) -> Result<String, CommandError> {
    // Git answers a full object name with itself, without looking for the object.
    if crate::engine::land_proposals::is_full_lowercase_oid(rev) {
        return Ok(rev.to_string());
    }
    let raw = git(repo, &["rev-parse", "--verify", rev])?;
    let sha = String::from_utf8_lossy(&raw).trim().to_string();
    if sha.is_empty() {
        return Err(CommandError::plain(format!(
            "empty SHA resolved for '{rev}'"
        )));
    }
    Ok(sha)
}

/// One file that differs between two commits, with its blobs where the trees were
/// read in this process.
struct ChangedFile {
    path: String,
    status: String,
    before: Option<gix::ObjectId>,
    after: Option<gix::ObjectId>,
}

/// The objects a fingerprint reads. The Land Queue takes a fingerprint of every lane
/// it lands, and each child started for one counts against the spawn budget of the
/// whole batch, so they are read in this process. Git is asked wherever `gix` might
/// answer something else.
struct LocalObjects<'a> {
    repo: &'a Path,
    gix: Option<gix::Repository>,
}

impl<'a> LocalObjects<'a> {
    fn open(repo: &'a Path) -> Self {
        let gix = crate::engine::gix_pool::open_repo(repo, "gix diff fingerprint")
            .ok()
            .flatten()
            .filter(|gix| {
                !crate::engine::land_queue::has_quarantine_gix_blockers(gix, gix.common_dir())
            });
        Self { repo, gix }
    }

    /// The files that differ between two commits. A rename is a file deleted and a
    /// file added.
    fn changed_files(&self, base: &str, head: &str) -> Result<Vec<ChangedFile>, CommandError> {
        if let Some(files) = self.changed_files_gix(base, head) {
            return Ok(files);
        }
        let raw = git(
            self.repo,
            &["diff", "--name-status", "-z", "--no-renames", base, head],
        )?;
        Ok(parse_name_status_z(&raw)
            .into_iter()
            .map(|(path, status)| ChangedFile {
                path,
                status,
                before: None,
                after: None,
            })
            .collect())
    }

    fn changed_files_gix(&self, base: &str, head: &str) -> Option<Vec<ChangedFile>> {
        #[cfg(test)]
        if crate::engine::process::forced_failure_matches_arg("diff") {
            return None;
        }
        let gix = self.gix.as_ref()?;
        let tree_of = |commit: &str| {
            let id = gix::ObjectId::from_hex(commit.as_bytes()).ok()?;
            let commit = gix.try_find_object(id).ok()??.try_into_commit().ok()?;
            let tree = commit.tree_id().ok()?.detach();
            Some(tree)
        };
        let (before, after) = (tree_of(base)?, tree_of(head)?);
        let mut files = Vec::new();
        diff_trees(gix, Some(before), Some(after), "", 0, &mut files)?;
        Some(files)
    }

    /// The bytes of `rel_path` in `commit`, whose blob is `id` where that is known.
    fn blob(&self, id: Option<gix::ObjectId>, commit: &str, rel_path: &str) -> Option<Vec<u8>> {
        if let Some(data) = id.and_then(|id| self.blob_gix(id)) {
            return Some(data);
        }
        let spec = format!("{commit}:{rel_path}");
        git(self.repo, &["cat-file", "-p", &spec]).ok()
    }

    fn blob_gix(&self, id: gix::ObjectId) -> Option<Vec<u8>> {
        #[cfg(test)]
        if crate::engine::process::forced_failure_matches_arg("cat-file") {
            return None;
        }
        let gix = self.gix.as_ref()?;
        if gix.find_header(id).ok()?.size() > MAX_INPROCESS_BLOB_BYTES as u64 {
            return None;
        }
        let object = gix.try_find_object(id).ok()??;
        (object.kind == gix::object::Kind::Blob).then(|| object.data.to_vec())
    }
}

/// Bounds of a tree comparison in this process; git makes the ones beyond them.
const MAX_TREE_DEPTH: usize = 128;
const MAX_CHANGED_FILES: usize = 100_000;

/// Adds the files that differ between two trees to `files`. `None` leaves the
/// comparison to git: a tree that cannot be read, a name that is not UTF-8, a changed
/// submodule (the configuration decides whether git lists it), or too much of it.
fn diff_trees(
    repo: &gix::Repository,
    before: Option<gix::ObjectId>,
    after: Option<gix::ObjectId>,
    prefix: &str,
    depth: usize,
    files: &mut Vec<ChangedFile>,
) -> Option<()> {
    if depth > MAX_TREE_DEPTH {
        return None;
    }
    let mut old = tree_entries(repo, before)?;
    let new = tree_entries(repo, after)?;
    let names: BTreeSet<String> = old.keys().chain(new.keys()).cloned().collect();
    for name in names {
        let (was, is) = (old.remove(&name), new.get(&name).copied());
        if was == is {
            continue;
        }
        let is_submodule = |entry: Option<(EntryKind, gix::ObjectId)>| {
            entry.is_some_and(|(kind, _)| kind == EntryKind::Commit)
        };
        if is_submodule(was) || is_submodule(is) {
            return None;
        }
        // A file that became a folder, or the other way round, is both.
        let folder = |entry: Option<(EntryKind, gix::ObjectId)>| {
            entry.and_then(|(kind, id)| (kind == EntryKind::Tree).then_some(id))
        };
        let file = |entry: Option<(EntryKind, gix::ObjectId)>| {
            entry.and_then(|(kind, id)| (kind != EntryKind::Tree).then_some(id))
        };
        let path = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        if folder(was).is_some() || folder(is).is_some() {
            diff_trees(repo, folder(was), folder(is), &path, depth + 1, files)?;
        }
        let status = match (file(was), file(is)) {
            (None, None) => continue,
            (None, Some(_)) => "added",
            (Some(_), None) => "deleted",
            (Some(_), Some(_)) => "modified",
        };
        files.push(ChangedFile {
            path,
            status: status.to_string(),
            before: file(was),
            after: file(is),
        });
        if files.len() > MAX_CHANGED_FILES {
            return None;
        }
    }
    Some(())
}

/// The entries of `tree` by name, none for a tree that is not there.
fn tree_entries(
    repo: &gix::Repository,
    tree: Option<gix::ObjectId>,
) -> Option<BTreeMap<String, (EntryKind, gix::ObjectId)>> {
    let mut entries = BTreeMap::new();
    let Some(tree) = tree else {
        return Some(entries);
    };
    let tree = repo.find_tree(tree).ok()?;
    for entry in tree.iter() {
        let entry = entry.ok()?;
        let name = std::str::from_utf8(entry.filename()).ok()?.to_string();
        entries.insert(name, (entry.mode().kind(), entry.oid().to_owned()));
    }
    Some(entries)
}

fn parse_name_status_z(raw: &[u8]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut parts = raw.split(|&b| b == 0).peekable();
    while let Some(status_bytes) = parts.next() {
        if status_bytes.is_empty() {
            continue;
        }
        let status_str = String::from_utf8_lossy(status_bytes);
        let code = status_str.chars().next().unwrap_or('M');
        let Some(path_bytes) = parts.next() else {
            break;
        };
        let path = String::from_utf8_lossy(path_bytes).into_owned();
        let status = match code {
            'A' => "added",
            'D' => "deleted",
            'R' => {
                if let Some(new_path) = parts.next() {
                    out.push((
                        String::from_utf8_lossy(new_path).into_owned(),
                        "renamed".to_string(),
                    ));
                }
                continue;
            }
            _ => "modified",
        };
        out.push((path, status.to_string()));
    }
    out
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex_encode(&hasher.finalize())
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn run_git(repo: &Path, args: &[&str]) -> String {
        crate::test_support::git_stdout(repo, args)
            .trim()
            .to_string()
    }

    fn init_repo_with_file(rel_path: &str, content: &str) -> (TempDir, String) {
        let dir = TempDir::new().expect("tempdir");
        run_git(dir.path(), &["init", "-b", "main"]);
        crate::test_support::trust_repo(dir.path());
        run_git(dir.path(), &["config", "user.email", "test@example.com"]);
        run_git(dir.path(), &["config", "user.name", "Test User"]);
        let full = dir.path().join(rel_path);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&full, content).expect("write base file");
        run_git(dir.path(), &["add", rel_path]);
        run_git(dir.path(), &["commit", "-m", "base"]);
        let base_sha = run_git(dir.path(), &["rev-parse", "HEAD"]);
        (dir, base_sha)
    }

    fn commit_variant(
        repo: &Path,
        base_sha: &str,
        branch: &str,
        rel_path: &str,
        content: &str,
    ) -> String {
        run_git(repo, &["checkout", "-B", branch, base_sha]);
        fs::write(repo.join(rel_path), content).expect("write variant");
        run_git(repo, &["add", rel_path]);
        run_git(repo, &["commit", "-m", branch]);
        let sha = run_git(repo, &["rev-parse", "HEAD"]);
        run_git(repo, &["checkout", "main"]);
        sha
    }

    /// The Land Queue keeps fingerprints and compares them later, so one read in
    /// this process has to equal the one git's answers give for the same commits.
    #[test]
    fn a_fingerprint_is_the_same_read_in_process_and_through_git() {
        let (dir, _) = init_repo_with_file("src/lib.rs", "pub fn a() -> i64 {\n    1\n}\n");
        let repo = dir.path();
        for (path, content) in [
            ("gone.txt", "gone\n"),
            ("swap", "a file\n"),
            ("deep/er/old.rs", "pub fn old() {}\n"),
            ("turned/one.txt", "one\n"),
        ] {
            fs::create_dir_all(repo.join(path).parent().unwrap()).unwrap();
            fs::write(repo.join(path), content).unwrap();
        }
        run_git(repo, &["add", "-A"]);
        run_git(repo, &["commit", "-m", "more"]);
        let base = run_git(repo, &["rev-parse", "HEAD"]);

        fs::write(repo.join("src/lib.rs"), "pub fn a() -> i64 {\n    2\n}\n").unwrap();
        fs::write(repo.join("deep/er/new.rs"), "pub fn new() {}\n").unwrap();
        fs::write(repo.join("data.bin"), b"\0\x01binary").unwrap();
        fs::remove_file(repo.join("gone.txt")).unwrap();
        fs::remove_file(repo.join("swap")).unwrap();
        fs::create_dir(repo.join("swap")).unwrap();
        fs::write(repo.join("swap/inner.txt"), "now a folder\n").unwrap();
        fs::remove_dir_all(repo.join("turned")).unwrap();
        fs::write(repo.join("turned"), "now a file\n").unwrap();
        run_git(repo, &["add", "-A"]);
        run_git(repo, &["commit", "-m", "change"]);
        let head = run_git(repo, &["rev-parse", "HEAD"]);

        let listed = |objects: &LocalObjects<'_>| {
            let mut files: Vec<_> = objects
                .changed_files(&base, &head)
                .unwrap()
                .into_iter()
                .map(|file| {
                    let blob = |id, commit: &str, there: bool| {
                        there.then(|| objects.blob(id, commit, &file.path).unwrap())
                    };
                    let before = blob(file.before, &base, file.status != "added");
                    let after = blob(file.after, &head, file.status != "deleted");
                    (file.path.clone(), file.status.clone(), before, after)
                })
                .collect();
            files.sort();
            files
        };
        let in_process = LocalObjects::open(repo);
        assert!(in_process.gix.is_some(), "nothing here needs git");
        let through_git = LocalObjects { repo, gix: None };
        let spawned = || crate::engine::process::spawn_log::spawns_in(repo).len();

        let before = spawned();
        let found = listed(&in_process);
        assert_eq!(spawned(), before, "read in this process");
        assert_eq!(found.len(), 8, "{found:?}");
        assert_eq!(found, listed(&through_git));
        assert!(spawned() > before, "git was asked");

        let before = spawned();
        let fingerprint = compute_diff_fingerprint(repo, &base, &head).unwrap();
        assert_eq!(spawned(), before, "read in this process");
        assert!(fingerprint.complete);
    }

    #[test]
    fn type1_distinguishes_identical_edits_in_distinct_functions() {
        let base = "pub fn alpha(x: i64) -> i64 {\n    x + 1\n}\n\npub fn beta(x: i64) -> i64 {\n    x + 1\n}\n";
        let (dir, base_sha) = init_repo_with_file("lib.rs", base);

        let edit_alpha = "pub fn alpha(x: i64) -> i64 {\n    x + 2\n}\n\npub fn beta(x: i64) -> i64 {\n    x + 1\n}\n";
        let edit_beta = "pub fn alpha(x: i64) -> i64 {\n    x + 1\n}\n\npub fn beta(x: i64) -> i64 {\n    x + 2\n}\n";

        let sha_a = commit_variant(dir.path(), &base_sha, "alpha", "lib.rs", edit_alpha);
        let sha_b = commit_variant(dir.path(), &base_sha, "beta", "lib.rs", edit_beta);

        let fp_a = compute_diff_fingerprint(dir.path(), &base_sha, &sha_a).expect("fp_a");
        let fp_b = compute_diff_fingerprint(dir.path(), &base_sha, &sha_b).expect("fp_b");

        assert!(fp_a.complete && fp_b.complete);
        assert_ne!(
            fp_a.type1_hash, fp_b.type1_hash,
            "identical token edits in different functions must not collide"
        );
        assert_ne!(
            compare_diff_fingerprints(&fp_a, &fp_b, DEFAULT_TYPE3_THRESHOLD).kind,
            AstMatchKind::Type1Exact
        );
    }

    #[test]
    fn cluster_diff_candidates_groups_patch_id_type1_and_advisory_type2_without_pr_refs() {
        let base = "pub fn compute(values: &[i64]) -> i64 {\n    0\n}\n";
        let (dir, base_sha) = init_repo_with_file("src/calc.rs", base);

        let body_a = r#"pub fn compute(values: &[i64]) -> i64 {
    let mut total = 0;
    for &item in values {
        if item > 10 {
            total += item * 2;
        } else if item > 0 {
            total += item + 1;
        } else {
            total -= item;
        }
    }
    total
}
"#;
        // Formatting + comment variant (different patch-id, same Type-1 exact AST delta).
        let body_a_commented = r#"// Equivalent implementation with comments and formatting changes
pub fn compute(
    values: &[i64]
) -> i64 {
    let mut total = 0;
    for &item in values {
        if item > 10 {
            total += item * 2; // double large items
        } else if item > 0 {
            total += item + 1;
        } else {
            total -= item;
        }
    }
    total
}
"#;
        // Renamed locals + different literal (advisory Type-2 structural match, never deterministic).
        let body_renamed = r#"pub fn compute(items: &[i64]) -> i64 {
    let mut acc = 0;
    for &elem in items {
        if elem > 99 {
            acc += elem * 3;
        } else if elem > 0 {
            acc += elem + 5;
        } else {
            acc -= elem;
        }
    }
    acc
}
"#;

        let sha_p1 = commit_variant(dir.path(), &base_sha, "lane-1", "src/calc.rs", body_a);
        let sha_p2 = commit_variant(dir.path(), &base_sha, "lane-2", "src/calc.rs", body_a);
        let sha_t1 = commit_variant(
            dir.path(),
            &base_sha,
            "lane-3",
            "src/calc.rs",
            body_a_commented,
        );
        let sha_t2 = commit_variant(dir.path(), &base_sha, "lane-4", "src/calc.rs", body_renamed);

        let candidates = vec![
            DiffCandidate {
                id: "lane-1".to_string(),
                base_rev: base_sha.clone(),
                head_rev: sha_p1,
            },
            DiffCandidate {
                id: "lane-2".to_string(),
                base_rev: base_sha.clone(),
                head_rev: sha_p2,
            },
            DiffCandidate {
                id: "lane-3".to_string(),
                base_rev: base_sha.clone(),
                head_rev: sha_t1,
            },
            DiffCandidate {
                id: "lane-4".to_string(),
                base_rev: base_sha,
                head_rev: sha_t2,
            },
        ];

        let report = cluster_diff_candidates(dir.path(), &candidates, DEFAULT_TYPE3_THRESHOLD)
            .expect("cluster report");

        assert_eq!(report.deterministic_clusters.len(), 1);
        let det = &report.deterministic_clusters[0];
        assert!(det.deterministic);
        assert_eq!(det.match_kind, DedupMatchKind::Type1Exact);
        assert_eq!(det.member_ids, vec!["lane-1", "lane-2", "lane-3"]);

        assert_eq!(report.advisory_clusters.len(), 1);
        let adv = &report.advisory_clusters[0];
        assert!(!adv.deterministic);
        assert_eq!(adv.match_kind, DedupMatchKind::Type2Structural);
        assert_eq!(adv.member_ids, vec!["lane-1", "lane-4"]);
    }

    #[test]
    #[ignore = "benchmark: run with --ignored --nocapture"]
    fn bench_interleaved_min_of_n_concurrent_branches() {
        use std::time::Instant;

        let base = "pub fn unrelated(v: i64) -> i64 {\n    v + 1\n}\n\npub fn target(x: i64) -> i64 {\n    x + 1\n}\n";
        let (dir, base_sha) = init_repo_with_file("src/lib.rs", base);
        let repo = dir.path();

        let sizes = [10usize, 50, 100];
        let rounds = 3usize;
        let max_branches = *sizes.iter().max().unwrap();

        // Create 100 concurrent branches locally (mix of PatchId duplicates,
        // Type1Exact comment/formatting duplicates, and distinct edits).
        let mut all_candidates = Vec::with_capacity(max_branches);
        for i in 0..max_branches {
            let src = match i % 4 {
                0 => "pub fn unrelated(v: i64) -> i64 {\n    v + 1\n}\n\npub fn target(x: i64) -> i64 {\n    x * 2 + 1\n}\n".to_string(),
                1 => format!(
                    "// branch {i} comment variant\npub fn unrelated(v: i64) -> i64 {{\n    v + 1\n}}\n\npub fn target(\n    x: i64\n) -> i64 {{\n    x * 2 /* dup */ + 1\n}}\n"
                ),
                _ => format!(
                    "pub fn unrelated(v: i64) -> i64 {{\n    v + 1\n}}\n\npub fn target(x: i64) -> i64 {{\n    x + {}\n}}\n",
                    i + 10
                ),
            };
            let sha = commit_variant(
                repo,
                &base_sha,
                &format!("bench-{i:03}"),
                "src/lib.rs",
                &src,
            );
            all_candidates.push(DiffCandidate {
                id: format!("bench-{i:03}"),
                base_rev: base_sha.clone(),
                head_rev: sha,
            });
        }

        // Interleaved min-of-N timing across [10, 50, 100] branches.
        let mut min_ms = [f64::MAX; 3];
        for _round in 0..rounds {
            for (slot, &n) in sizes.iter().enumerate() {
                let started = Instant::now();
                let report =
                    cluster_diff_candidates(repo, &all_candidates[..n], DEFAULT_TYPE3_THRESHOLD)
                        .expect("cluster bench");
                let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
                if elapsed_ms < min_ms[slot] {
                    min_ms[slot] = elapsed_ms;
                }
                assert!(
                    !report.deterministic_clusters.is_empty(),
                    "expected deterministic cluster for n={n}"
                );
            }
        }

        for (slot, &n) in sizes.iter().enumerate() {
            println!(
                "diff_dedup interleaved min-of-{rounds} ({n} branches): {:.2} ms (0 forge API calls)",
                min_ms[slot]
            );
        }
    }
}
