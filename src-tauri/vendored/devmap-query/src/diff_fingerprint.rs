//! Deterministic AST diff-fingerprint API for PR deduplication, blast-scoped
//! review verification caching, and semantic change comparison.
//!
//! For a commit range `<base>..<head>` (or `<base>` against the working tree),
//! this module reads changed files strictly from local Git objects (zero forge
//! API calls), extracts before/after `declaration_hash` and `BodySignature`
//! (`exact`, `structural`, `nodes`, `sketch`) via `devmap-extract`, and emits:
//!
//! - `type1_hash`: canonical SHA-256 over changed AST symbols' exact signatures
//!   (comment-immune and format-immune).
//! - `type2_hash`: canonical SHA-256 over changed AST symbols' structural
//!   signatures (blind to identifier/literal renames).
//! - `non_ast_digest`: canonical SHA-256 over raw bytes of non-AST, unparsed,
//!   binary, or deleted changed files so auto-close policies only trigger when
//!   non-AST files are also byte-identical.
//! - `sketch`: lane-wise minimum 32-lane MinHash AST shingle sketch aggregated
//!   over changed symbol bodies with `nodes >= MIN_SIGNATURE_NODES` for Type-3
//!   near-clone Jaccard similarity scoring.

use devmap_extract::model::{BodySignature, SHINGLE_SKETCH_LEN};
use serde::{Deserialize, Serialize};
#[cfg(feature = "parse")]
use sha2::{Digest, Sha256};

#[cfg(feature = "parse")]
use anyhow::{bail, Context, Result};
#[cfg(feature = "parse")]
use devmap_extract::model::{
    ExtractedSymbol, Extraction, ExtractionEngine, ParseOutcome, SymbolKind,
};
#[cfg(feature = "parse")]
use std::collections::{BTreeMap, BTreeSet};
#[cfg(feature = "parse")]
use std::path::Path;

/// Wire schema version for [`DiffFingerprint`].
pub const DIFF_FINGERPRINT_SCHEMA_VERSION: u32 = 1;

/// Minimum AST node count for a body signature to be eligible for Type-1/2/3
/// diff-fingerprint aggregation. Mirrors `devmap_extract::clonesig::MIN_SIGNATURE_NODES`.
pub const DIFF_FINGERPRINT_MIN_NODES: u32 = 32;

/// Default MinHash Jaccard similarity threshold for flagging Type-3 near-clone PRs.
pub const DEFAULT_TYPE3_JACCARD_THRESHOLD: f32 = 0.60;

/// How a symbol changed between `<base>` and `<head>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffSymbolChangeKind {
    Added,
    Modified,
    Removed,
}

/// Before/after AST signature record for one changed symbol in a diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffSymbolFingerprint {
    pub path: String,
    pub qualified_name: String,
    pub kind: String,
    pub change_kind: DiffSymbolChangeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_declaration_hash: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_declaration_hash: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_body: Option<BodySignature>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_body: Option<BodySignature>,
    /// Raw SHA-256 of the post-image symbol source span when `after_body` is absent
    /// (for example, small bodies below `MIN_SIGNATURE_NODES`), ensuring callers
    /// fail closed rather than treating short-body edits as identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_source_sha256: Option<String>,
}

/// Per-file summary recorded in [`DiffFingerprint`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffFileFingerprint {
    pub path: String,
    /// Git status code: `"added"`, `"modified"`, `"deleted"`.
    pub status: String,
    pub is_ast_parsed: bool,
    /// Raw SHA-256 of post-image bytes for non-AST / unparsed / binary files
    /// (or `"deleted"` sentinel for deletions).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_sha256: Option<String>,
}

/// Current on-disk AST signature for a symbol in an extra inspected file
/// (used by blast-cone-scoped review subject hashing for 1-hop callers/callees).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymbolSignatureEntry {
    pub path: String,
    pub qualified_name: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declaration_hash: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<BodySignature>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_sha256: Option<String>,
}

/// Canonical AST diff fingerprint for a commit range `<base>..<head>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffFingerprint {
    pub schema_version: u32,
    pub base_sha: String,
    pub head_sha: String,
    /// Canonical Type-1 diff hash (comment-immune, format-immune exact AST).
    pub type1_hash: String,
    /// Canonical Type-2 diff hash (rename-immune structural AST).
    pub type2_hash: String,
    /// Canonical SHA-256 over all non-AST, unparsed, binary, or deleted files.
    pub non_ast_digest: String,
    /// Aggregated 32-lane MinHash AST shingle sketch across changed bodies
    /// with `nodes >= MIN_SIGNATURE_NODES`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sketch: Option<[u32; SHINGLE_SKETCH_LEN]>,
    /// Number of changed symbol bodies that contributed a `BodySignature`.
    pub signed_body_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub symbols: Vec<DiffSymbolFingerprint>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed_files: Vec<DiffFileFingerprint>,
    /// Optional symbol signatures extracted from extra requested files (e.g.
    /// 1-hop blast cone files on disk).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_symbols: Vec<SymbolSignatureEntry>,
    /// True only when every indexable changed source file parsed cleanly with
    /// a tree-sitter grammar.
    pub complete: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub degraded_reasons: Vec<String>,
}

/// Classification of two diff fingerprints compared in Stage 2 PR dedup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffMatchKind {
    None,
    Type1ExactAst,
    Type2StructuralAst,
    Type3NearClone,
}

impl DiffMatchKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Type1ExactAst => "type1_exact",
            Self::Type2StructuralAst => "type2_structural",
            Self::Type3NearClone => "type3_near_clone",
        }
    }
}

/// Result of comparing two [`DiffFingerprint`] values.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiffFingerprintComparison {
    pub match_kind: DiffMatchKind,
    pub type1_match: bool,
    pub type2_match: bool,
    pub non_ast_identical: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sketch_jaccard: Option<f32>,
    /// True ONLY when Type-1 exact AST matches, non-AST digests are identical,
    /// both fingerprints are complete, and at least one signed body matched.
    pub safe_auto_close: bool,
}

/// Estimated Jaccard similarity between two 32-lane MinHash AST shingle sketches.
pub fn sketch_jaccard(a: &[u32; SHINGLE_SKETCH_LEN], b: &[u32; SHINGLE_SKETCH_LEN]) -> f32 {
    let matches = a.iter().zip(b.iter()).filter(|(x, y)| x == y).count();
    matches as f32 / SHINGLE_SKETCH_LEN as f32
}

/// Compare two [`DiffFingerprint`]s for Type-1 exact, Type-2 structural, and
/// Type-3 MinHash near-clone equivalence.
pub fn compare_diff_fingerprints(
    a: &DiffFingerprint,
    b: &DiffFingerprint,
    min_jaccard: f32,
) -> DiffFingerprintComparison {
    let non_ast_identical = a.non_ast_digest == b.non_ast_digest;
    let has_ast_signal = !a.symbols.is_empty() && !b.symbols.is_empty();
    let has_signed = a.signed_body_count > 0 && b.signed_body_count > 0;
    let type1_match = has_ast_signal && !a.type1_hash.is_empty() && a.type1_hash == b.type1_hash;
    let type2_match = has_signed && !a.type2_hash.is_empty() && a.type2_hash == b.type2_hash;
    let jaccard = match (a.sketch, b.sketch) {
        (Some(sa), Some(sb)) => Some(sketch_jaccard(&sa, &sb)),
        _ => None,
    };

    if type1_match && non_ast_identical {
        let safe_auto_close = a.complete && b.complete && has_signed;
        return DiffFingerprintComparison {
            match_kind: DiffMatchKind::Type1ExactAst,
            type1_match: true,
            type2_match: true,
            non_ast_identical: true,
            sketch_jaccard: jaccard.or(Some(1.0)),
            safe_auto_close,
        };
    }

    if type2_match {
        return DiffFingerprintComparison {
            match_kind: DiffMatchKind::Type2StructuralAst,
            type1_match,
            type2_match: true,
            non_ast_identical,
            sketch_jaccard: jaccard.or(Some(1.0)),
            safe_auto_close: false,
        };
    }

    if let Some(score) = jaccard {
        if score >= min_jaccard {
            return DiffFingerprintComparison {
                match_kind: DiffMatchKind::Type3NearClone,
                type1_match: false,
                type2_match: false,
                non_ast_identical,
                sketch_jaccard: Some(score),
                safe_auto_close: false,
            };
        }
    }

    DiffFingerprintComparison {
        match_kind: DiffMatchKind::None,
        type1_match,
        type2_match,
        non_ast_identical,
        sketch_jaccard: jaccard,
        safe_auto_close: false,
    }
}

#[cfg(feature = "parse")]
fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex_encode(&hasher.finalize())
}

#[cfg(feature = "parse")]
fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

#[cfg(feature = "parse")]
fn symbol_key(sym: &ExtractedSymbol) -> String {
    if sym.qualified_name.is_empty() {
        sym.name.clone()
    } else {
        sym.qualified_name.clone()
    }
}

#[cfg(feature = "parse")]
fn is_clean_treesitter(ext: &Extraction) -> bool {
    matches!(ext.parse_outcome, ParseOutcome::Clean)
        && matches!(ext.engine, ExtractionEngine::TreeSitter { .. })
}

#[cfg(feature = "parse")]
fn symbol_source_sha256(source: &str, sym: &ExtractedSymbol) -> Option<String> {
    let bytes = source.as_bytes();
    let slice = bytes.get(sym.span.start_byte..sym.span.end_byte)?;
    Some(sha256_hex(slice))
}

#[cfg(feature = "parse")]
fn fold_sketch(acc: &mut Option<[u32; SHINGLE_SKETCH_LEN]>, sketch: [u32; SHINGLE_SKETCH_LEN]) {
    match acc {
        None => *acc = Some(sketch),
        Some(existing) => {
            for (slot, val) in existing.iter_mut().zip(sketch.iter()) {
                if *val < *slot {
                    *slot = *val;
                }
            }
        }
    }
}

#[cfg(feature = "parse")]
fn parse_name_status_z(raw: &[u8]) -> Vec<(String, String)> {
    let parts: Vec<&[u8]> = raw.split(|&b| b == 0).filter(|p| !p.is_empty()).collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 1 < parts.len() {
        let status_raw = String::from_utf8_lossy(parts[i]);
        let path_raw = String::from_utf8_lossy(parts[i + 1]).to_string();
        let status = match status_raw.chars().next().unwrap_or('M') {
            'A' => "added",
            'D' => "deleted",
            _ => "modified",
        };
        out.push((path_raw, status.to_string()));
        i += 2;
    }
    out
}

#[cfg(feature = "parse")]
fn is_tool_state_path(path: &str) -> bool {
    devmap_extract::paths::STATE_DIR_NAMES
        .iter()
        .any(|dir| path == *dir || path.starts_with(&format!("{dir}/")))
        || path == ".gitpulse"
        || path.starts_with(".gitpulse/")
}

#[cfg(feature = "parse")]
fn read_git_blob(repo_root: &Path, rev: &str, rel_path: &str) -> Option<Vec<u8>> {
    let spec = format!("{rev}:{rel_path}");
    crate::stacked::run_git_checked(repo_root, &["show", &spec]).ok()
}

#[cfg(feature = "parse")]
fn diff_file_symbols(
    rel_path: &str,
    status: &str,
    before_bytes: Option<&[u8]>,
    after_bytes: Option<&[u8]>,
    symbols_out: &mut Vec<DiffSymbolFingerprint>,
    degraded: &mut Vec<String>,
) -> DiffFileFingerprint {
    if status == "deleted" {
        if let Some(bytes) = before_bytes {
            if !bytes.contains(&0) && devmap_extract::is_indexable_source(rel_path) {
                if let Ok(before_src) = std::str::from_utf8(bytes) {
                    let before_ext = devmap_extract::extract_file(rel_path, before_src);
                    if is_clean_treesitter(&before_ext) {
                        for sym in before_ext
                            .symbols
                            .iter()
                            .filter(|s| s.kind != SymbolKind::File)
                        {
                            symbols_out.push(DiffSymbolFingerprint {
                                path: rel_path.to_string(),
                                qualified_name: symbol_key(sym),
                                kind: format!("{:?}", sym.kind),
                                change_kind: DiffSymbolChangeKind::Removed,
                                before_declaration_hash: sym.declaration_hash,
                                after_declaration_hash: None,
                                before_body: sym.body_signature,
                                after_body: None,
                                after_source_sha256: None,
                            });
                        }
                        return DiffFileFingerprint {
                            path: rel_path.to_string(),
                            status: status.to_string(),
                            is_ast_parsed: true,
                            raw_sha256: Some("deleted".to_string()),
                        };
                    }
                }
            }
        }
        return DiffFileFingerprint {
            path: rel_path.to_string(),
            status: status.to_string(),
            is_ast_parsed: false,
            raw_sha256: Some("deleted".to_string()),
        };
    }

    let Some(after_raw) = after_bytes else {
        degraded.push(format!("unreadable_post_image:{rel_path}"));
        return DiffFileFingerprint {
            path: rel_path.to_string(),
            status: status.to_string(),
            is_ast_parsed: false,
            raw_sha256: None,
        };
    };

    if after_raw.contains(&0) || !devmap_extract::is_indexable_source(rel_path) {
        return DiffFileFingerprint {
            path: rel_path.to_string(),
            status: status.to_string(),
            is_ast_parsed: false,
            raw_sha256: Some(sha256_hex(after_raw)),
        };
    }

    let Ok(after_src) = std::str::from_utf8(after_raw) else {
        return DiffFileFingerprint {
            path: rel_path.to_string(),
            status: status.to_string(),
            is_ast_parsed: false,
            raw_sha256: Some(sha256_hex(after_raw)),
        };
    };

    let after_ext = devmap_extract::extract_file(rel_path, after_src);
    if !matches!(after_ext.engine, ExtractionEngine::TreeSitter { .. }) {
        // Non-tree-sitter files (e.g. Markdown, JSON, YAML, TOML) are cleanly
        // covered by their raw SHA-256 in `non_ast_digest` rather than degraded.
        return DiffFileFingerprint {
            path: rel_path.to_string(),
            status: status.to_string(),
            is_ast_parsed: false,
            raw_sha256: Some(sha256_hex(after_raw)),
        };
    }
    if !matches!(after_ext.parse_outcome, ParseOutcome::Clean) {
        degraded.push(format!("partial_treesitter_parse:{rel_path}"));
        return DiffFileFingerprint {
            path: rel_path.to_string(),
            status: status.to_string(),
            is_ast_parsed: false,
            raw_sha256: Some(sha256_hex(after_raw)),
        };
    }

    let mut before_map: BTreeMap<String, (&ExtractedSymbol, Option<String>)> = BTreeMap::new();
    let before_ext_holder: Option<(String, Extraction)>;
    if let Some(before_raw) = before_bytes {
        if !before_raw.contains(&0) {
            if let Ok(before_src) = std::str::from_utf8(before_raw) {
                let ext = devmap_extract::extract_file(rel_path, before_src);
                if !is_clean_treesitter(&ext) {
                    degraded.push(format!("partial_treesitter_base_parse:{rel_path}"));
                    return DiffFileFingerprint {
                        path: rel_path.to_string(),
                        status: status.to_string(),
                        is_ast_parsed: false,
                        raw_sha256: Some(sha256_hex(after_raw)),
                    };
                }
                before_ext_holder = Some((before_src.to_string(), ext));
            } else {
                before_ext_holder = None;
            }
        } else {
            before_ext_holder = None;
        }
    } else {
        before_ext_holder = None;
    }

    if let Some((ref before_src, ref ext)) = before_ext_holder {
        for sym in ext.symbols.iter().filter(|s| s.kind != SymbolKind::File) {
            before_map.insert(
                symbol_key(sym),
                (sym, symbol_source_sha256(before_src, sym)),
            );
        }
    }

    let mut after_map: BTreeMap<String, (&ExtractedSymbol, Option<String>)> = BTreeMap::new();
    for sym in after_ext
        .symbols
        .iter()
        .filter(|s| s.kind != SymbolKind::File)
    {
        after_map.insert(symbol_key(sym), (sym, symbol_source_sha256(after_src, sym)));
    }

    for (qname, (after_sym, after_src_hash)) in &after_map {
        match before_map.get(qname) {
            None => {
                symbols_out.push(DiffSymbolFingerprint {
                    path: rel_path.to_string(),
                    qualified_name: qname.clone(),
                    kind: format!("{:?}", after_sym.kind),
                    change_kind: DiffSymbolChangeKind::Added,
                    before_declaration_hash: None,
                    after_declaration_hash: after_sym.declaration_hash,
                    before_body: None,
                    after_body: after_sym.body_signature,
                    after_source_sha256: if after_sym.body_signature.is_none() {
                        after_src_hash.clone()
                    } else {
                        None
                    },
                });
            }
            Some((before_sym, before_src_hash)) => {
                let decl_changed = before_sym.declaration_hash != after_sym.declaration_hash;
                let body_changed = match (before_sym.body_signature, after_sym.body_signature) {
                    (Some(b), Some(a)) => b.exact != a.exact,
                    (None, None) => before_src_hash != after_src_hash,
                    _ => true,
                };
                if decl_changed || body_changed {
                    symbols_out.push(DiffSymbolFingerprint {
                        path: rel_path.to_string(),
                        qualified_name: qname.clone(),
                        kind: format!("{:?}", after_sym.kind),
                        change_kind: DiffSymbolChangeKind::Modified,
                        before_declaration_hash: before_sym.declaration_hash,
                        after_declaration_hash: after_sym.declaration_hash,
                        before_body: before_sym.body_signature,
                        after_body: after_sym.body_signature,
                        after_source_sha256: if after_sym.body_signature.is_none() {
                            after_src_hash.clone()
                        } else {
                            None
                        },
                    });
                }
            }
        }
    }

    for (qname, (before_sym, _)) in &before_map {
        if !after_map.contains_key(qname) {
            symbols_out.push(DiffSymbolFingerprint {
                path: rel_path.to_string(),
                qualified_name: qname.clone(),
                kind: format!("{:?}", before_sym.kind),
                change_kind: DiffSymbolChangeKind::Removed,
                before_declaration_hash: before_sym.declaration_hash,
                after_declaration_hash: None,
                before_body: before_sym.body_signature,
                after_body: None,
                after_source_sha256: None,
            });
        }
    }

    DiffFileFingerprint {
        path: rel_path.to_string(),
        status: status.to_string(),
        is_ast_parsed: true,
        raw_sha256: None,
    }
}

#[cfg(feature = "parse")]
fn finalize_fingerprint(
    base_sha: String,
    head_sha: String,
    mut symbols: Vec<DiffSymbolFingerprint>,
    mut changed_files: Vec<DiffFileFingerprint>,
    mut extra_symbols: Vec<SymbolSignatureEntry>,
    mut degraded_reasons: Vec<String>,
) -> DiffFingerprint {
    symbols.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then_with(|| a.qualified_name.cmp(&b.qualified_name))
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| a.change_kind.cmp(&b.change_kind))
    });
    changed_files.sort_by(|a, b| a.path.cmp(&b.path));
    extra_symbols.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then_with(|| a.qualified_name.cmp(&b.qualified_name))
            .then_with(|| a.kind.cmp(&b.kind))
    });
    degraded_reasons.sort();
    degraded_reasons.dedup();

    let mut type1_hasher = Sha256::new();
    let mut type2_hasher = Sha256::new();
    let mut non_ast_hasher = Sha256::new();
    let mut sketch: Option<[u32; SHINGLE_SKETCH_LEN]> = None;
    let mut signed_body_count = 0usize;

    // Type-1 canonical hash: exact AST signatures per changed symbol.
    for sym in &symbols {
        type1_hasher.update(b"sym\0");
        type1_hasher.update(sym.path.as_bytes());
        type1_hasher.update(b"\0");
        type1_hasher.update(sym.qualified_name.as_bytes());
        type1_hasher.update(b"\0");
        type1_hasher.update(sym.kind.as_bytes());
        type1_hasher.update(b"\0");
        type1_hasher.update([sym.change_kind as u8]);
        type1_hasher.update(sym.before_declaration_hash.unwrap_or(0).to_le_bytes());
        type1_hasher.update(sym.after_declaration_hash.unwrap_or(0).to_le_bytes());
        type1_hasher.update(sym.before_body.map(|b| b.exact).unwrap_or(0).to_le_bytes());
        type1_hasher.update(sym.after_body.map(|b| b.exact).unwrap_or(0).to_le_bytes());
        if let Some(ref src_hash) = sym.after_source_sha256 {
            type1_hasher.update(b"src\0");
            type1_hasher.update(src_hash.as_bytes());
        }

        // Type-2 canonical hash: structural AST signatures sorted by (path, kind, structural)
        // so renaming a local variable or helper keeps type2_hash stable.
        let active_body = sym.after_body.or(sym.before_body);
        if let Some(body) = active_body {
            if body.nodes >= DIFF_FINGERPRINT_MIN_NODES {
                signed_body_count += 1;
                if let Some(s) = body.sketch {
                    fold_sketch(&mut sketch, s);
                }
            }
        }
    }

    // Sort structural tuples independently of symbol name for Type-2 stability.
    let mut type2_entries: Vec<(&str, &str, u8, u64, u64)> = symbols
        .iter()
        .filter_map(|sym| {
            let b_struct = sym
                .before_body
                .filter(|b| b.nodes >= DIFF_FINGERPRINT_MIN_NODES)
                .map(|b| b.structural)
                .unwrap_or(0);
            let a_struct = sym
                .after_body
                .filter(|b| b.nodes >= DIFF_FINGERPRINT_MIN_NODES)
                .map(|b| b.structural)
                .unwrap_or(0);
            if b_struct == 0 && a_struct == 0 {
                return None;
            }
            Some((
                sym.path.as_str(),
                sym.kind.as_str(),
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

    // Non-AST file digest over non-AST, unparsed, binary, or deleted files.
    for f in &changed_files {
        if !f.is_ast_parsed || f.status == "deleted" {
            non_ast_hasher.update(b"file\0");
            non_ast_hasher.update(f.path.as_bytes());
            non_ast_hasher.update(b"\0");
            non_ast_hasher.update(f.status.as_bytes());
            non_ast_hasher.update(b"\0");
            if let Some(ref digest) = f.raw_sha256 {
                non_ast_hasher.update(digest.as_bytes());
            }
            non_ast_hasher.update(b"\0");
        }
    }

    let type1_hash = if symbols.is_empty() {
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
    let complete = degraded_reasons.is_empty();

    DiffFingerprint {
        schema_version: DIFF_FINGERPRINT_SCHEMA_VERSION,
        base_sha,
        head_sha,
        type1_hash,
        type2_hash,
        non_ast_digest,
        sketch,
        signed_body_count,
        symbols,
        changed_files,
        extra_symbols,
        complete,
        degraded_reasons,
    }
}

/// Extract on-disk AST symbol signatures for a list of repository-relative paths
/// (used by blast-cone-scoped review subject hashing for 1-hop callers/callees).
#[cfg(feature = "parse")]
pub fn extract_file_symbol_signatures(
    repo_root: &Path,
    rel_paths: &[String],
) -> (Vec<SymbolSignatureEntry>, Vec<String>) {
    let mut entries = Vec::new();
    let mut degraded = Vec::new();
    let unique: BTreeSet<&str> = rel_paths.iter().map(String::as_str).collect();
    for rel_path in unique {
        let full = repo_root.join(rel_path);
        let Ok(raw) = std::fs::read(&full) else {
            degraded.push(format!("extra_file_unreadable:{rel_path}"));
            continue;
        };
        if raw.contains(&0) || !devmap_extract::is_indexable_source(rel_path) {
            degraded.push(format!("extra_file_non_ast:{rel_path}"));
            continue;
        }
        let Ok(src) = std::str::from_utf8(&raw) else {
            degraded.push(format!("extra_file_non_utf8:{rel_path}"));
            continue;
        };
        let ext = devmap_extract::extract_file(rel_path, src);
        if !is_clean_treesitter(&ext) {
            degraded.push(format!("extra_file_partial_parse:{rel_path}"));
            continue;
        }
        for sym in ext.symbols.iter().filter(|s| s.kind != SymbolKind::File) {
            entries.push(SymbolSignatureEntry {
                path: rel_path.to_string(),
                qualified_name: symbol_key(sym),
                kind: format!("{:?}", sym.kind),
                declaration_hash: sym.declaration_hash,
                body: sym.body_signature,
                source_sha256: if sym.body_signature.is_none() {
                    symbol_source_sha256(src, sym)
                } else {
                    None
                },
            });
        }
    }
    (entries, degraded)
}

/// Compute a deterministic AST [`DiffFingerprint`] for `<base_rev>..<head_rev>`
/// strictly against local Git objects (zero forge API calls).
#[cfg(feature = "parse")]
pub fn compute_diff_fingerprint(
    repo_root: &Path,
    base_rev: &str,
    head_rev: &str,
) -> Result<DiffFingerprint> {
    compute_diff_fingerprint_with_extra(repo_root, base_rev, head_rev, &[])
}

/// Like [`compute_diff_fingerprint`], optionally extracting symbol signatures
/// from `extra_files` on disk.
#[cfg(feature = "parse")]
pub fn compute_diff_fingerprint_with_extra(
    repo_root: &Path,
    base_rev: &str,
    head_rev: &str,
    extra_files: &[String],
) -> Result<DiffFingerprint> {
    let base_sha = String::from_utf8(
        crate::stacked::run_git_checked(repo_root, &["rev-parse", "--verify", base_rev])
            .with_context(|| format!("resolving base revision '{base_rev}'"))?,
    )?
    .trim()
    .to_string();
    let head_sha = String::from_utf8(
        crate::stacked::run_git_checked(repo_root, &["rev-parse", "--verify", head_rev])
            .with_context(|| format!("resolving head revision '{head_rev}'"))?,
    )?
    .trim()
    .to_string();

    if base_sha.is_empty() || head_sha.is_empty() {
        bail!("empty commit SHA resolved for '{base_rev}..{head_rev}'");
    }

    let raw_diff = crate::stacked::run_git_checked(
        repo_root,
        &[
            "diff",
            "--name-status",
            "-z",
            "--no-renames",
            &base_sha,
            &head_sha,
        ],
    )?;

    let mut symbols = Vec::new();
    let mut changed_files = Vec::new();
    let mut degraded = Vec::new();

    for (rel_path, status) in parse_name_status_z(&raw_diff) {
        if is_tool_state_path(&rel_path) {
            continue;
        }
        let before_bytes = if status == "added" {
            None
        } else {
            read_git_blob(repo_root, &base_sha, &rel_path)
        };
        let after_bytes = if status == "deleted" {
            None
        } else {
            read_git_blob(repo_root, &head_sha, &rel_path)
        };
        let file_fp = diff_file_symbols(
            &rel_path,
            &status,
            before_bytes.as_deref(),
            after_bytes.as_deref(),
            &mut symbols,
            &mut degraded,
        );
        changed_files.push(file_fp);
    }

    let (extra_symbols, extra_degraded) = extract_file_symbol_signatures(repo_root, extra_files);
    degraded.extend(extra_degraded);

    Ok(finalize_fingerprint(
        base_sha,
        head_sha,
        symbols,
        changed_files,
        extra_symbols,
        degraded,
    ))
}

/// Compute a deterministic AST [`DiffFingerprint`] comparing `<base_rev>`
/// against the live working tree on disk (tracked modifications + untracked
/// non-ignored files), plus optional `extra_files` on disk.
#[cfg(feature = "parse")]
pub fn compute_working_tree_diff_fingerprint(
    repo_root: &Path,
    base_rev: &str,
    extra_files: &[String],
) -> Result<DiffFingerprint> {
    let base_sha = String::from_utf8(
        crate::stacked::run_git_checked(repo_root, &["rev-parse", "--verify", base_rev])
            .with_context(|| format!("resolving base revision '{base_rev}'"))?,
    )?
    .trim()
    .to_string();

    let raw_diff = crate::stacked::run_git_checked(
        repo_root,
        &["diff", "--name-status", "-z", "--no-renames", &base_sha],
    )?;

    let mut path_status: BTreeMap<String, String> = BTreeMap::new();
    for (p, s) in parse_name_status_z(&raw_diff) {
        if !is_tool_state_path(&p) {
            path_status.insert(p, s);
        }
    }

    if let Ok(untracked) = crate::stacked::run_git_checked(
        repo_root,
        &["ls-files", "--others", "--exclude-standard", "-z"],
    ) {
        for raw in untracked.split(|&b| b == 0).filter(|s| !s.is_empty()) {
            if let Ok(p) = std::str::from_utf8(raw) {
                if !is_tool_state_path(p) {
                    path_status
                        .entry(p.to_string())
                        .or_insert_with(|| "added".to_string());
                }
            }
        }
    }

    let mut symbols = Vec::new();
    let mut changed_files = Vec::new();
    let mut degraded = Vec::new();

    for (rel_path, status) in path_status {
        let before_bytes = if status == "added" {
            None
        } else {
            read_git_blob(repo_root, &base_sha, &rel_path)
        };
        let after_bytes = if status == "deleted" {
            None
        } else {
            std::fs::read(repo_root.join(&rel_path)).ok()
        };
        let file_fp = diff_file_symbols(
            &rel_path,
            &status,
            before_bytes.as_deref(),
            after_bytes.as_deref(),
            &mut symbols,
            &mut degraded,
        );
        changed_files.push(file_fp);
    }

    let (extra_symbols, extra_degraded) = extract_file_symbol_signatures(repo_root, extra_files);
    degraded.extend(extra_degraded);

    Ok(finalize_fingerprint(
        base_sha,
        "WORKTREE".to_string(),
        symbols,
        changed_files,
        extra_symbols,
        degraded,
    ))
}

#[cfg(test)]
#[cfg(feature = "parse")]
mod tests {
    use super::*;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .expect("git command");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn init_temp_repo() -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("devmap-diff-fp-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-b", "main"]);
        git(&dir, &["config", "user.email", "test@example.com"]);
        git(&dir, &["config", "user.name", "Test"]);
        dir
    }

    const BASE_RS: &str = r#"
pub fn compute_score(items: &[i64], factor: i64) -> i64 {
    let mut total: i64 = 0;
    for value in items {
        if *value > 0 {
            total += (*value) * factor;
        } else {
            total -= *value;
        }
    }
    if total > 1000 {
        return 1000;
    }
    total
}
"#;

    const BRANCH_A_RS: &str = r#"
pub fn compute_score(items: &[i64], factor: i64) -> i64 {
    let mut total: i64 = 1;
    for value in items {
        if *value > 0 {
            total += (*value) * factor + 2;
        } else {
            total -= *value;
        }
    }
    if total > 2000 {
        return 2000;
    }
    total
}
"#;

    const BRANCH_B_COMMENT_RS: &str = r#"
pub fn compute_score(items: &[i64], factor: i64) -> i64 {
    // Different explanatory comment and extra whitespace
    let mut total: i64 = 1;
    for value in items {
        if *value > 0 {
            // Adjust positive contribution
            total += (*value) * factor + 2;
        } else {
            total -= *value;
        }
    }
    if total > 2000 {
        return 2000;
    }
    total
}
"#;

    const BRANCH_C_RENAME_RS: &str = r#"
pub fn compute_score(items: &[i64], factor: i64) -> i64 {
    let mut acc: i64 = 1;
    for elem in items {
        if *elem > 0 {
            acc += (*elem) * factor + 2;
        } else {
            acc -= *elem;
        }
    }
    if acc > 2000 {
        return 2000;
    }
    acc
}
"#;

    const BRANCH_D_NEAR_CLONE_RS: &str = r#"
pub fn compute_score(items: &[i64], factor: i64) -> i64 {
    let mut total: i64 = 1;
    let bonus: i64 = 3;
    for value in items {
        if *value > 0 {
            total += (*value) * factor + 2;
        } else {
            total -= *value;
        }
    }
    if total > 2000 {
        return 2000;
    }
    total + bonus
}
"#;

    #[test]
    fn type1_type2_type3_diff_fingerprint_detection() {
        let dir = init_temp_repo();
        std::fs::write(dir.join("lib.rs"), BASE_RS).unwrap();
        git(&dir, &["add", "lib.rs"]);
        git(&dir, &["commit", "-m", "base"]);
        let base_sha = git(&dir, &["rev-parse", "HEAD"]);

        let commit_branch = |name: &str, content: &str| -> String {
            git(&dir, &["checkout", "-B", name, &base_sha]);
            std::fs::write(dir.join("lib.rs"), content).unwrap();
            git(&dir, &["add", "lib.rs"]);
            git(&dir, &["commit", "-m", name]);
            git(&dir, &["rev-parse", "HEAD"])
        };

        let sha_a = commit_branch("branch-a", BRANCH_A_RS);
        let sha_b = commit_branch("branch-b-comment", BRANCH_B_COMMENT_RS);
        let sha_c = commit_branch("branch-c-rename", BRANCH_C_RENAME_RS);
        let sha_d = commit_branch("branch-d-near", BRANCH_D_NEAR_CLONE_RS);

        let fp_a = compute_diff_fingerprint(&dir, &base_sha, &sha_a).unwrap();
        let fp_b = compute_diff_fingerprint(&dir, &base_sha, &sha_b).unwrap();
        let fp_c = compute_diff_fingerprint(&dir, &base_sha, &sha_c).unwrap();
        let fp_d = compute_diff_fingerprint(&dir, &base_sha, &sha_d).unwrap();

        assert!(fp_a.complete);
        assert!(fp_a.signed_body_count >= 1);
        assert!(fp_a.sketch.is_some());

        // Type-1: comment-only difference matches exact AST and is safe for auto-close.
        let cmp_ab = compare_diff_fingerprints(&fp_a, &fp_b, DEFAULT_TYPE3_JACCARD_THRESHOLD);
        assert_eq!(cmp_ab.match_kind, DiffMatchKind::Type1ExactAst);
        assert!(cmp_ab.type1_match);
        assert!(cmp_ab.safe_auto_close);

        // Type-2: local variable rename matches structural AST, never auto-closes.
        let cmp_ac = compare_diff_fingerprints(&fp_a, &fp_c, DEFAULT_TYPE3_JACCARD_THRESHOLD);
        assert_eq!(cmp_ac.match_kind, DiffMatchKind::Type2StructuralAst);
        assert!(!cmp_ac.type1_match);
        assert!(cmp_ac.type2_match);
        assert!(!cmp_ac.safe_auto_close);

        // Type-3: minor statement insertion produces MinHash Jaccard similarity above threshold, never auto-closes.
        let cmp_ad = compare_diff_fingerprints(&fp_a, &fp_d, 0.50);
        assert_eq!(cmp_ad.match_kind, DiffMatchKind::Type3NearClone);
        assert!(cmp_ad.sketch_jaccard.unwrap() >= 0.50);
        assert!(!cmp_ad.safe_auto_close);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn non_ast_file_difference_blocks_safe_auto_close() {
        let dir = init_temp_repo();
        std::fs::write(dir.join("lib.rs"), BASE_RS).unwrap();
        std::fs::write(dir.join("notes.txt"), "initial\n").unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-m", "base"]);
        let base_sha = git(&dir, &["rev-parse", "HEAD"]);

        git(&dir, &["checkout", "-B", "pr1", &base_sha]);
        std::fs::write(dir.join("lib.rs"), BRANCH_A_RS).unwrap();
        std::fs::write(dir.join("notes.txt"), "pr1 note\n").unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-m", "pr1"]);
        let sha1 = git(&dir, &["rev-parse", "HEAD"]);

        git(&dir, &["checkout", "-B", "pr2", &base_sha]);
        std::fs::write(dir.join("lib.rs"), BRANCH_B_COMMENT_RS).unwrap();
        std::fs::write(dir.join("notes.txt"), "pr2 different note\n").unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-m", "pr2"]);
        let sha2 = git(&dir, &["rev-parse", "HEAD"]);

        let fp1 = compute_diff_fingerprint(&dir, &base_sha, &sha1).unwrap();
        let fp2 = compute_diff_fingerprint(&dir, &base_sha, &sha2).unwrap();
        let cmp = compare_diff_fingerprints(&fp1, &fp2, DEFAULT_TYPE3_JACCARD_THRESHOLD);
        assert!(!cmp.non_ast_identical);
        assert!(!cmp.safe_auto_close);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
