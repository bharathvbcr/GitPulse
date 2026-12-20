// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Canonical edit-atom representation and unified-diff parser.
//!
//! Unified diff hunks often bundle multiple independent changes that happen to
//! sit within 3 context lines of each other. Splitting hunks on interior
//! context lines into minimal contiguous [`EditAtom`]s prevents artificial
//! collisions when two Best-of-N candidates edit different lines in the same
//! file while preserving exact base line spans for deterministic consensus.

use crate::engine::best_of_n::CandidateMetrics;
use crate::engine::research_patch_fusion::FusionError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Canonical identity key for an [`EditAtom`], enabling deterministic grouping
/// across candidates without relying on raw diff formatting or hunk context.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct EditAtomKey {
    /// Repository-relative POSIX path.
    pub path: String,
    /// 1-based starting line in the base file (0 for pure insertion at BOF / new file).
    pub base_start: usize,
    /// Number of base lines replaced or deleted (`0` for a pure insertion).
    pub base_len: usize,
    /// Deterministic SHA-256 hex digest of the canonical edit payload.
    pub payload_hash: String,
}

/// One atomic contiguous edit against a shared `base_oid`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditAtom {
    /// Repository-relative POSIX path (post-image path for normal edits, pre-image for deletes).
    pub path: String,
    /// 1-based starting line in the base file (`0` when inserting before line 1 or new file).
    pub base_start: usize,
    /// Number of base lines removed/replaced by this atom (`0` for pure insertion).
    pub base_len: usize,
    /// 1-based starting line in the candidate's post-image file.
    pub new_start: usize,
    /// Number of added/replacement lines in this atom.
    pub new_len: usize,
    /// Exact base lines removed by this atom (without leading `'-'`).
    pub removed_lines: Vec<String>,
    /// Exact replacement lines inserted by this atom (without leading `'+'`).
    pub added_lines: Vec<String>,
    /// Up to 3 preceding context lines for diagnostics and verification.
    pub context_before: Vec<String>,
    /// Up to 3 trailing context lines for diagnostics and verification.
    pub context_after: Vec<String>,
    /// Whether `path` matches Waylode/DevCouncil's canonical test-path rules (`dc_glob`).
    pub is_test_path: bool,
    /// True when the candidate creates this file (`--- /dev/null`).
    pub is_new_file: bool,
    /// True when the candidate deletes this file (`+++ /dev/null`).
    pub is_deleted_file: bool,
    /// File mode observed in the diff header if present (e.g. `"100644"` or `"100755"`).
    pub file_mode: Option<String>,
    /// Deterministic SHA-256 hex digest over `(path, base_start, base_len, removed, added, flags)`.
    pub payload_hash: String,
}

impl EditAtom {
    /// Returns the canonical [`EditAtomKey`] for grouping and consensus counting.
    pub fn key(&self) -> EditAtomKey {
        EditAtomKey {
            path: self.path.clone(),
            base_start: self.base_start,
            base_len: self.base_len,
            payload_hash: self.payload_hash.clone(),
        }
    }

    /// Exclusive base-line end bound (`base_start + base_len`).
    pub fn base_end(&self) -> usize {
        self.base_start.saturating_add(self.base_len)
    }

    /// Returns true if two atoms on the same file touch overlapping base-line
    /// spans (or insert at the exact same base line with differing payloads).
    pub fn conflicts_with(&self, other: &Self) -> bool {
        if self.path != other.path {
            return false;
        }
        if self.payload_hash == other.payload_hash {
            return false;
        }
        if self.is_new_file || other.is_new_file || self.is_deleted_file || other.is_deleted_file {
            return true;
        }
        // Pure insertions conflict if they target the exact same insertion point
        // or land inside another atom's deleted/replaced span.
        if self.base_len == 0 && other.base_len == 0 {
            return self.base_start == other.base_start;
        }
        if self.base_len == 0 {
            return self.base_start >= other.base_start && self.base_start < other.base_end();
        }
        if other.base_len == 0 {
            return other.base_start >= self.base_start && other.base_start < self.base_end();
        }
        // Two non-empty spans [s1, e1) and [s2, e2) overlap iff s1 < e2 && s2 < e1.
        self.base_start < other.base_end() && other.base_start < self.base_end()
    }
}

/// Summary of parsed atoms per file for telemetry and diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilePatchSummary {
    pub path: String,
    pub atom_count: usize,
    pub is_test_path: bool,
    pub binary_skipped: bool,
}

/// One Best-of-N candidate represented by its parsed edit atoms and metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CandidatePatch {
    pub candidate_id: String,
    pub base_oid: String,
    pub head_oid: Option<String>,
    pub raw_diff: String,
    pub atoms: Vec<EditAtom>,
    pub metrics: CandidateMetrics,
}

impl CandidatePatch {
    /// Parses `raw_diff` against `base_oid` into a [`CandidatePatch`].
    pub fn from_diff(
        candidate_id: impl Into<String>,
        base_oid: impl Into<String>,
        head_oid: Option<String>,
        raw_diff: impl Into<String>,
        metrics: CandidateMetrics,
    ) -> Result<Self, FusionError> {
        let raw_diff = raw_diff.into();
        let atoms = parse_unified_diff(&raw_diff)?;
        Ok(Self {
            candidate_id: candidate_id.into(),
            base_oid: base_oid.into(),
            head_oid,
            raw_diff,
            atoms,
            metrics,
        })
    }

    /// Returns only the edit atoms targeting test files (`dc_glob::test_paths::is_test_path`).
    pub fn test_atoms(&self) -> Vec<EditAtom> {
        extract_test_atoms(&self.atoms)
    }

    /// Returns only the edit atoms targeting non-test (production) files.
    pub fn production_atoms(&self) -> Vec<EditAtom> {
        self.atoms
            .iter()
            .filter(|atom| !atom.is_test_path)
            .cloned()
            .collect()
    }
}

/// Extracts edit atoms that belong to test files using `dc_glob::test_paths::is_test_path`.
pub fn extract_test_atoms(atoms: &[EditAtom]) -> Vec<EditAtom> {
    atoms
        .iter()
        .filter(|atom| atom.is_test_path)
        .cloned()
        .collect()
}

/// Computes the deterministic SHA-256 payload hash for an edit atom.
pub fn compute_payload_hash(
    path: &str,
    base_start: usize,
    base_len: usize,
    removed_lines: &[String],
    added_lines: &[String],
    is_new_file: bool,
    is_deleted_file: bool,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(path.as_bytes());
    hasher.update([0u8]);
    hasher.update(base_start.to_le_bytes());
    hasher.update(base_len.to_le_bytes());
    hasher.update([u8::from(is_new_file), u8::from(is_deleted_file)]);
    hasher.update((removed_lines.len() as u64).to_le_bytes());
    for line in removed_lines {
        hasher.update((line.len() as u64).to_le_bytes());
        hasher.update(line.as_bytes());
    }
    hasher.update((added_lines.len() as u64).to_le_bytes());
    for line in added_lines {
        hasher.update((line.len() as u64).to_le_bytes());
        hasher.update(line.as_bytes());
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

#[derive(Debug, Default)]
struct FileHeaderState {
    old_path: Option<String>,
    new_path: Option<String>,
    is_new_file: bool,
    is_deleted_file: bool,
    is_binary: bool,
    file_mode: Option<String>,
}

impl FileHeaderState {
    fn effective_path(&self) -> Option<String> {
        if self.is_deleted_file {
            self.old_path.clone()
        } else {
            self.new_path.clone().or_else(|| self.old_path.clone())
        }
    }
}

/// Parses a standard `git diff` unified diff string into canonical [`EditAtom`]s.
///
/// Multi-change hunks separated by context lines are split into minimal
/// contiguous edit atoms so independent edits within the same file compose
/// without spurious span overlap. Binary file sections are skipped safely.
pub fn parse_unified_diff(diff: &str) -> Result<Vec<EditAtom>, FusionError> {
    let mut atoms = Vec::new();
    let lines: Vec<&str> = diff.lines().collect();
    let mut i = 0usize;
    let mut file_state = FileHeaderState::default();

    while i < lines.len() {
        let line = lines[i];

        if let Some(rest) = line.strip_prefix("diff --git ") {
            file_state = FileHeaderState::default();
            if let Some((a_path, b_path)) = parse_diff_git_paths(rest) {
                file_state.old_path = Some(a_path);
                file_state.new_path = Some(b_path);
            }
            i += 1;
            continue;
        }

        if let Some(mode) = line.strip_prefix("new file mode ") {
            file_state.is_new_file = true;
            file_state.file_mode = Some(mode.trim().to_string());
            i += 1;
            continue;
        }

        if line.starts_with("deleted file mode ") {
            file_state.is_deleted_file = true;
            i += 1;
            continue;
        }

        if let Some(mode) = line.strip_prefix("new mode ") {
            file_state.file_mode = Some(mode.trim().to_string());
            i += 1;
            continue;
        }

        if line.starts_with("Binary files ") || line == "GIT binary patch" {
            file_state.is_binary = true;
            i += 1;
            continue;
        }

        if let Some(rest) = line.strip_prefix("--- ") {
            let trimmed = rest.trim();
            if trimmed == "/dev/null" {
                file_state.is_new_file = true;
            } else {
                file_state.old_path = Some(strip_diff_prefix(trimmed, "a/"));
            }
            i += 1;
            continue;
        }

        if let Some(rest) = line.strip_prefix("+++ ") {
            let trimmed = rest.trim();
            if trimmed == "/dev/null" {
                file_state.is_deleted_file = true;
            } else {
                file_state.new_path = Some(strip_diff_prefix(trimmed, "b/"));
            }
            i += 1;
            continue;
        }

        if line.starts_with("@@ ") {
            if file_state.is_binary {
                i += 1;
                continue;
            }
            let path = file_state.effective_path().ok_or_else(|| {
                FusionError::InvalidDiff(format!("hunk header before file path at line {}", i + 1))
            })?;
            let (old_start, _old_len, new_start, _new_len) = parse_hunk_header(line)?;
            i += 1;

            let mut hunk_lines = Vec::new();
            while i < lines.len() {
                let hline = lines[i];
                if hline.starts_with("diff --git ")
                    || hline.starts_with("@@ ")
                    || hline.starts_with("--- ")
                    || hline.starts_with("+++ ")
                {
                    break;
                }
                if hline.starts_with("\\ No newline at end of file") {
                    i += 1;
                    continue;
                }
                if hline.starts_with(' ') || hline.starts_with('+') || hline.starts_with('-') {
                    hunk_lines.push(hline);
                } else if hline.is_empty() {
                    // Some diff generators emit a bare empty line for an empty context line.
                    hunk_lines.push(" ");
                } else {
                    break;
                }
                i += 1;
            }

            split_hunk_into_atoms(
                &path,
                old_start,
                new_start,
                &hunk_lines,
                file_state.is_new_file,
                file_state.is_deleted_file,
                file_state.file_mode.as_deref(),
                &mut atoms,
            );
            continue;
        }

        i += 1;
    }

    Ok(atoms)
}

#[allow(clippy::too_many_arguments)]
fn split_hunk_into_atoms(
    path: &str,
    hunk_old_start: usize,
    hunk_new_start: usize,
    hunk_lines: &[&str],
    is_new_file: bool,
    is_deleted_file: bool,
    file_mode: Option<&str>,
    out: &mut Vec<EditAtom>,
) {
    let is_test_path = dc_glob::is_test_path(path);
    let mut old_line = hunk_old_start;
    let mut new_line = hunk_new_start;
    let mut idx = 0usize;
    let mut recent_context: Vec<String> = Vec::new();

    while idx < hunk_lines.len() {
        let line = hunk_lines[idx];
        if let Some(ctx) = line.strip_prefix(' ') {
            recent_context.push(ctx.to_string());
            if recent_context.len() > 3 {
                recent_context.remove(0);
            }
            old_line += 1;
            new_line += 1;
            idx += 1;
            continue;
        }

        // Start of a contiguous change block (`-` and/or `+` lines).
        let atom_old_start = old_line;
        let atom_new_start = new_line;
        let mut removed = Vec::new();
        let mut added = Vec::new();

        while idx < hunk_lines.len() {
            let cur = hunk_lines[idx];
            if let Some(rem) = cur.strip_prefix('-') {
                removed.push(rem.to_string());
                old_line += 1;
                idx += 1;
            } else if let Some(add) = cur.strip_prefix('+') {
                added.push(add.to_string());
                new_line += 1;
                idx += 1;
            } else {
                break;
            }
        }

        let mut context_after = Vec::new();
        for look in &hunk_lines[idx..] {
            if let Some(ctx) = look.strip_prefix(' ') {
                context_after.push(ctx.to_string());
                if context_after.len() == 3 {
                    break;
                }
            } else {
                break;
            }
        }

        let base_len = removed.len();
        let new_len = added.len();
        // For a pure insertion against an existing file with `old_start == 0`
        // (empty base file), keep `base_start = 0`; otherwise use the 1-based
        // base line before which insertion happens.
        let base_start = if is_new_file { 0 } else { atom_old_start };
        let payload_hash = compute_payload_hash(
            path,
            base_start,
            base_len,
            &removed,
            &added,
            is_new_file,
            is_deleted_file,
        );

        out.push(EditAtom {
            path: path.to_string(),
            base_start,
            base_len,
            new_start: atom_new_start,
            new_len,
            removed_lines: removed,
            added_lines: added,
            context_before: recent_context.clone(),
            context_after,
            is_test_path,
            is_new_file,
            is_deleted_file,
            file_mode: file_mode.map(ToString::to_string),
            payload_hash,
        });
    }
}

fn parse_diff_git_paths(rest: &str) -> Option<(String, String)> {
    // Handle standard unquoted `a/<path> b/<path>` and quoted `"a/<path>" "b/<path>"`.
    let trimmed = rest.trim();
    if let Some(split_idx) = trimmed.find(" b/") {
        let a_raw = trimmed[..split_idx].trim();
        let b_raw = trimmed[split_idx + 1..].trim();
        return Some((
            strip_diff_prefix(a_raw, "a/"),
            strip_diff_prefix(b_raw, "b/"),
        ));
    }
    None
}

fn strip_diff_prefix(raw: &str, prefix: &str) -> String {
    let unquoted = raw
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(raw);
    // Strip optional trailing tab + timestamp from `--- a/foo\t2026-...`.
    let path_only = unquoted.split('\t').next().unwrap_or(unquoted);
    path_only
        .strip_prefix(prefix)
        .unwrap_or(path_only)
        .to_string()
}

fn parse_hunk_header(line: &str) -> Result<(usize, usize, usize, usize), FusionError> {
    // Format: `@@ -old_start[,old_len] +new_start[,new_len] @@[ optional heading]`
    let rest = line
        .strip_prefix("@@ ")
        .ok_or_else(|| FusionError::InvalidDiff(format!("malformed hunk header: {line}")))?;
    let end = rest
        .find(" @@")
        .ok_or_else(|| FusionError::InvalidDiff(format!("unterminated hunk header: {line}")))?;
    let range_spec = &rest[..end];
    let mut parts = range_spec.split_whitespace();
    let old_part = parts
        .next()
        .and_then(|p| p.strip_prefix('-'))
        .ok_or_else(|| FusionError::InvalidDiff(format!("missing old range: {line}")))?;
    let new_part = parts
        .next()
        .and_then(|p| p.strip_prefix('+'))
        .ok_or_else(|| FusionError::InvalidDiff(format!("missing new range: {line}")))?;
    let (old_start, old_len) = parse_range_pair(old_part, line)?;
    let (new_start, new_len) = parse_range_pair(new_part, line)?;
    Ok((old_start, old_len, new_start, new_len))
}

fn parse_range_pair(spec: &str, full_line: &str) -> Result<(usize, usize), FusionError> {
    if let Some((start_s, len_s)) = spec.split_once(',') {
        let start = start_s
            .parse::<usize>()
            .map_err(|_| FusionError::InvalidDiff(format!("invalid range start in {full_line}")))?;
        let len = len_s
            .parse::<usize>()
            .map_err(|_| FusionError::InvalidDiff(format!("invalid range len in {full_line}")))?;
        Ok((start, len))
    } else {
        let start = spec
            .parse::<usize>()
            .map_err(|_| FusionError::InvalidDiff(format!("invalid range start in {full_line}")))?;
        Ok((start, 1))
    }
}

/// Applies a set of non-overlapping [`EditAtom`]s for a single file onto its
/// base text content, returning the reconstructed post-image content (or `None`
/// when the file is deleted).
///
/// Validates that every atom's `removed_lines` match the base content at
/// `base_start..base_start + base_len` so corrupted or stale patches fail
/// closed instead of silently producing broken code.
pub fn apply_atoms_to_content(
    path: &str,
    base_content: Option<&str>,
    atoms: &[EditAtom],
) -> Result<Option<String>, FusionError> {
    if atoms.is_empty() {
        return Ok(base_content.map(ToString::to_string));
    }

    if atoms.iter().any(|a| a.is_deleted_file) {
        return Ok(None);
    }

    if atoms.iter().any(|a| a.is_new_file) {
        let mut sorted: Vec<&EditAtom> = atoms.iter().collect();
        sorted.sort_by_key(|a| (a.new_start, &a.payload_hash));
        let mut lines = Vec::new();
        for atom in sorted {
            lines.extend(atom.added_lines.iter().cloned());
        }
        let mut out = lines.join("\n");
        if !lines.is_empty() {
            out.push('\n');
        }
        return Ok(Some(out));
    }

    let base_text = base_content.ok_or_else(|| FusionError::AtomApplicationConflict {
        path: path.to_string(),
        detail: "missing base file content for modification atom".to_string(),
    })?;
    let trailing_newline = base_text.ends_with('\n');
    let base_lines: Vec<String> = if base_text.is_empty() {
        Vec::new()
    } else {
        base_text.lines().map(ToString::to_string).collect()
    };

    let mut sorted: Vec<&EditAtom> = atoms.iter().collect();
    sorted.sort_by_key(|a| (a.base_start, a.base_len, &a.payload_hash));

    // Verify no overlap among sorted atoms.
    for pair in sorted.windows(2) {
        if pair[0].conflicts_with(pair[1]) {
            return Err(FusionError::AtomApplicationConflict {
                path: path.to_string(),
                detail: format!(
                    "overlapping atoms at base lines {}..{} and {}..{}",
                    pair[0].base_start,
                    pair[0].base_end(),
                    pair[1].base_start,
                    pair[1].base_end()
                ),
            });
        }
    }

    let mut result: Vec<String> = Vec::with_capacity(base_lines.len());
    // 0-based cursor into `base_lines`.
    let mut cursor = 0usize;

    for atom in sorted {
        // Compute 0-based start index in `base_lines`.
        // For unified diffs:
        // - Deletions/replacements (`base_len > 0`) start at 1-based `base_start`, so 0-based `base_start - 1`.
        // - Pure insertions (`base_len == 0`): git emits `@@ -N,0 +M,K @@` meaning "insert AFTER line N"
        //   when `N` is the hunk header's `old_start`, OR within a context-split hunk, `atom_old_start`
        //   is the 1-based line number of the NEXT base line, so 0-based index is `atom_old_start - 1`
        //   when `atom_old_start > 0` and `context_before` was present, or `N` when `hunk_old_start` was
        //   at BOF (`0`) / pure-add hunk.
        let start_idx = if atom.base_len == 0 {
            if atom.base_start == 0 {
                0
            } else if !atom.context_before.is_empty() {
                atom.base_start.saturating_sub(1)
            } else {
                // Pure-addition hunk `@@ -N,0 +M,K @@` inserts after 1-based line N -> 0-based index N.
                atom.base_start.min(base_lines.len())
            }
        } else {
            atom.base_start.saturating_sub(1)
        };

        if start_idx < cursor || start_idx > base_lines.len() {
            return Err(FusionError::AtomApplicationConflict {
                path: path.to_string(),
                detail: format!(
                    "atom start index {start_idx} out of order (cursor={cursor}, base_lines={})",
                    base_lines.len()
                ),
            });
        }

        // Copy unchanged base lines before this atom.
        result.extend_from_slice(&base_lines[cursor..start_idx]);

        // Verify removed lines match base lines.
        let end_idx = start_idx.saturating_add(atom.base_len);
        if end_idx > base_lines.len() {
            return Err(FusionError::AtomApplicationConflict {
                path: path.to_string(),
                detail: format!(
                    "atom end index {end_idx} exceeds base line count {}",
                    base_lines.len()
                ),
            });
        }
        if base_lines[start_idx..end_idx] != atom.removed_lines[..] {
            return Err(FusionError::AtomApplicationConflict {
                path: path.to_string(),
                detail: format!(
                    "base content mismatch at line {} (expected {} removed line(s))",
                    atom.base_start,
                    atom.removed_lines.len()
                ),
            });
        }

        // Emit added lines and advance cursor past removed lines.
        result.extend(atom.added_lines.iter().cloned());
        cursor = end_idx;
    }

    // Copy remaining tail of base file.
    result.extend_from_slice(&base_lines[cursor..]);

    let mut out = result.join("\n");
    if (trailing_newline || !base_text.is_empty()) && !result.is_empty() {
        out.push('\n');
    }
    Ok(Some(out))
}
