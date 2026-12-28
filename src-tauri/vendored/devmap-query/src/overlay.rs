//! Ephemeral Worktree Delta Overlays.
//!
//! Provides support for ephemeral, dirty working tree state overlaid on top of immutable base
//! graph and CAS AST storage. Implements `CAS_TOMBSTONE` marking and Roaring Bitmap chunked
//! bitsets for fast dirty node invalidation fulfilling Milestone 3 (F38).

use crate::model::{IndexState, RecoveryAction, SourceFreshness};
use devmap_extract::model::Extraction;
use devmap_store::{CsrGraphReader, IncrementalDigestEngine, StoredSymbol};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

pub const CAS_TOMBSTONE: &str = "CAS_TOMBSTONE";

/// Start of the marker of a tombstone for a path the lane was refused (a link
/// the repository does not contain). The rows are masked as for a deletion;
/// the rest of the marker is the refusal's reason.
pub const CAS_REFUSED_PREFIX: &str = "CAS_REFUSED: ";

/// Default maximum symbol diagnostics returned per category in [`SemanticConflictsReport`].
pub const DEFAULT_SEMANTIC_CONFLICTS_LIMIT: usize = 16;
/// Hard ceiling on symbol diagnostics returned per category in [`SemanticConflictsReport`].
pub const MAX_SEMANTIC_CONFLICTS_LIMIT: usize = 128;

/// Symbol reference resolved from a CSR node (schema-aligned with GitPulse `SemanticSymbolRef`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct SemanticSymbolRef {
    pub file_path: String,
    pub qualified_name: String,
}

/// 1-hop caller/callee symbol pair linking two dirty targets (schema-aligned with GitPulse).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct SemanticSymbolLink {
    pub caller_file: String,
    pub caller_symbol: String,
    pub callee_file: String,
    pub callee_symbol: String,
}

/// Cross-branch / multi-worktree semantic conflict report aligned with GitPulse's
/// `SemanticLaneConflict` symbol diagnostics.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SemanticConflictsReport {
    #[serde(default)]
    pub index_state: IndexState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_action: Option<RecoveryAction>,
    #[serde(default)]
    pub source_freshness: SourceFreshness,
    pub target_a: String,
    pub target_b: String,
    pub base_head_sha: Option<String>,
    #[serde(default)]
    pub merge_base_a: Option<String>,
    #[serde(default)]
    pub merge_base_b: Option<String>,
    /// `"clean"`, `"conflicts"`, or `"degraded"`.
    pub status: String,
    /// `true` when the CSR graph and base revision were verified without degradation.
    pub verified: bool,
    pub csr_graph_available: bool,
    pub csr_generation: Option<u64>,
    pub degraded_reason: Option<String>,
    #[serde(default)]
    pub diagnostic_note: Option<String>,
    /// `Some(true)` on conflicts, `Some(false)` when clean, `None` when degraded.
    pub has_conflicts: Option<bool>,
    /// `"same_csr_node"`, `"caller_callee_1hop"`, or `None` when clean/degraded.
    pub relation: Option<String>,
    pub direct_dirty_node_overlap: usize,
    pub caller_callee_linked_nodes: usize,
    #[serde(default)]
    pub direct_symbols: Vec<SemanticSymbolRef>,
    #[serde(default)]
    pub caller_callee_links: Vec<SemanticSymbolLink>,
    #[serde(default)]
    pub diagnostics_truncated: bool,
    #[serde(default)]
    pub truncated: bool,
}

impl SemanticConflictsReport {
    pub fn degraded(
        target_a: impl Into<String>,
        target_b: impl Into<String>,
        base_head_sha: Option<String>,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            index_state: IndexState::Ready,
            recovery_action: None,
            source_freshness: SourceFreshness::default(),
            target_a: target_a.into(),
            target_b: target_b.into(),
            base_head_sha,
            merge_base_a: None,
            merge_base_b: None,
            status: "degraded".to_string(),
            verified: false,
            csr_graph_available: false,
            csr_generation: None,
            degraded_reason: Some(reason.into()),
            diagnostic_note: None,
            has_conflicts: None,
            relation: None,
            direct_dirty_node_overlap: 0,
            caller_callee_linked_nodes: 0,
            direct_symbols: Vec::new(),
            caller_callee_links: Vec::new(),
            diagnostics_truncated: false,
            truncated: false,
        }
    }
}

/// Newly introduced call edge extracted on-demand from a target's added or modified file.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ConflictDeltaCallEdge {
    pub caller_file: String,
    pub caller_symbol: String,
    pub callee_target: String,
}

/// Target-side overlay delta collected from added and modified files absent from (or
/// updated relative to) the base CSR graph.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TargetConflictDelta {
    pub added_files: BTreeSet<String>,
    pub delta_symbols: BTreeSet<SemanticSymbolRef>,
    pub delta_call_edges: Vec<ConflictDeltaCallEdge>,
}

/// Inclusive 1-based line range on the old (base) side of a `--unified=0` diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OldLineRange {
    pub start: u32,
    pub end: u32,
}

/// One hunk of a `--unified=0` diff located on the base side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OldSideHunk {
    Modified(OldLineRange),
    Insertion { after: u32 },
    Unparsed,
}

/// Parse every `@@ -old_start[,old_lines] +... @@` header into one [`OldSideHunk`].
pub fn parse_old_side_ranges(diff: &str) -> Vec<OldSideHunk> {
    diff.lines()
        .filter(|line| line.starts_with("@@"))
        .map(|line| parse_hunk_header(line).unwrap_or(OldSideHunk::Unparsed))
        .collect()
}

fn parse_hunk_header(line: &str) -> Option<OldSideHunk> {
    let mut tokens = line.strip_prefix("@@ ")?.split_whitespace();
    let old = tokens.next()?.strip_prefix('-')?;
    tokens.next()?.strip_prefix('+')?;
    let (start, count) = match old.split_once(',') {
        Some((s, c)) => (s.parse::<u32>().ok()?, c.parse::<u32>().ok()?),
        None => (old.parse::<u32>().ok()?, 1),
    };
    match count {
        0 => Some(OldSideHunk::Insertion { after: start }),
        _ if start == 0 => None,
        _ => Some(OldSideHunk::Modified(OldLineRange {
            start,
            end: start.checked_add(count - 1)?,
        })),
    }
}

struct LineSpan<'a> {
    start: u32,
    end: u32,
    symbol: &'a StoredSymbol,
}

impl LineSpan<'_> {
    fn contains_lines(&self, first: u32, last: u32) -> bool {
        self.start <= first && last <= self.end
    }

    fn strictly_inside(&self, outer: &LineSpan<'_>) -> bool {
        outer.start <= self.start
            && self.end <= outer.end
            && (outer.start, outer.end) != (self.start, self.end)
    }
}

fn innermost<'a, 'b>(candidates: &[&'b LineSpan<'a>]) -> Vec<&'b LineSpan<'a>> {
    candidates
        .iter()
        .filter(|s| !candidates.iter().any(|t| t.strictly_inside(s)))
        .copied()
        .collect()
}

/// Structured result of intersecting `--unified=0` diff hunks with indexed symbol spans.
///
/// Distinguishes unparsed diff headers (`has_unparsed`, requiring fail-closed file-wide
/// fallback) from hunks that fall partially or completely outside indexed symbol spans
/// (`has_outside_span`, such as imports or newly added top-level symbols) while still
/// returning all innermost symbols overlapped by any hunk in `matched`.
#[derive(Debug, Clone, PartialEq)]
pub struct HunkSymbolResolution<'a> {
    pub matched: Vec<&'a StoredSymbol>,
    pub has_outside_span: bool,
    pub has_unparsed: bool,
}

/// Intersects `--unified=0` diff hunks with innermost indexed symbol line spans,
/// returning matched symbols alongside flags for outside-span and unparsed hunks.
pub fn resolve_hunk_touched_symbols_detailed<'a>(
    base_source: &str,
    symbols: &'a [StoredSymbol],
    hunks: &[OldSideHunk],
) -> HunkSymbolResolution<'a> {
    let has_unparsed = hunks.iter().any(|h| matches!(h, OldSideHunk::Unparsed));
    let spans: Vec<LineSpan<'a>> = symbols
        .iter()
        .filter(|s| !s.kind.eq_ignore_ascii_case("file"))
        .filter_map(|symbol| {
            let span = devmap_extract::model::Span {
                start_byte: symbol.span_start,
                end_byte: symbol.span_end,
            };
            let (start, end) = span.line_range(base_source);
            if start == 0 || end == 0 {
                return None;
            }
            Some(LineSpan {
                start,
                end: end.max(start),
                symbol,
            })
        })
        .collect();

    if spans.is_empty() {
        return HunkSymbolResolution {
            matched: Vec::new(),
            has_outside_span: true,
            has_unparsed,
        };
    }

    let mut bounds: Vec<u32> = spans
        .iter()
        .flat_map(|s| [s.start, s.end.saturating_add(1)])
        .collect();
    bounds.sort_unstable();
    bounds.dedup();
    let segments: Vec<(u32, u32, Vec<&LineSpan<'a>>)> = bounds
        .windows(2)
        .map(|w| {
            let (first, last) = (w[0], w[1] - 1);
            let cover: Vec<&LineSpan<'a>> = spans
                .iter()
                .filter(|s| s.contains_lines(first, last))
                .collect();
            (first, last, innermost(&cover))
        })
        .collect();

    let mut touched_indices: BTreeSet<usize> = BTreeSet::new();
    let ptr_to_idx: HashMap<*const StoredSymbol, usize> = symbols
        .iter()
        .enumerate()
        .map(|(i, s)| (s as *const StoredSymbol, i))
        .collect();

    let mut has_outside_span = false;
    for hunk in hunks {
        match *hunk {
            OldSideHunk::Modified(range) => {
                let mut covered = 0u64;
                let mut touched = Vec::new();
                for (first, last, owners) in &segments {
                    if *last < range.start || range.end < *first || owners.is_empty() {
                        continue;
                    }
                    covered += u64::from(range.end.min(*last) - range.start.max(*first)) + 1;
                    touched.extend(owners.iter().copied());
                }
                if covered != u64::from(range.end - range.start) + 1 {
                    has_outside_span = true;
                }
                for s in touched {
                    if let Some(&idx) = ptr_to_idx.get(&(s.symbol as *const StoredSymbol)) {
                        touched_indices.insert(idx);
                    }
                }
            }
            OldSideHunk::Insertion { after } => {
                let candidates: Vec<&LineSpan<'a>> = spans
                    .iter()
                    .filter(|s| after >= 1 && s.contains_lines(after, after.saturating_add(1)))
                    .collect();
                let owners = innermost(&candidates);
                if owners.is_empty() {
                    has_outside_span = true;
                } else {
                    for s in owners {
                        if let Some(&idx) = ptr_to_idx.get(&(s.symbol as *const StoredSymbol)) {
                            touched_indices.insert(idx);
                        }
                    }
                }
            }
            OldSideHunk::Unparsed => {}
        }
    }

    HunkSymbolResolution {
        matched: touched_indices.into_iter().map(|i| &symbols[i]).collect(),
        has_outside_span,
        has_unparsed,
    }
}

/// Intersects `--unified=0` diff hunks with innermost indexed symbol line spans.
/// Returns `None` when any hunk lies outside indexed symbol spans (such as top-level
/// imports or unparsed headers), signalling the caller to fall back to file-wide marking.
pub fn resolve_hunk_touched_symbols<'a>(
    base_source: &str,
    symbols: &'a [StoredSymbol],
    hunks: &[OldSideHunk],
) -> Option<Vec<&'a StoredSymbol>> {
    let resolution = resolve_hunk_touched_symbols_detailed(base_source, symbols, hunks);
    if resolution.has_unparsed || resolution.has_outside_span {
        None
    } else {
        Some(resolution.matched)
    }
}

#[cfg(feature = "parse")]
pub(crate) fn is_clean_tree_sitter_pair(base_ext: &Extraction, target_ext: &Extraction) -> bool {
    use devmap_extract::model::{ExtractionEngine, ParseOutcome};
    matches!(base_ext.parse_outcome, ParseOutcome::Clean)
        && matches!(target_ext.parse_outcome, ParseOutcome::Clean)
        && matches!(base_ext.engine, ExtractionEngine::TreeSitter { .. })
        && matches!(target_ext.engine, ExtractionEngine::TreeSitter { .. })
}

/// Returns `true` when `target_ext` removed an import (or a named binding from an import)
/// that was present in `base_ext`.
///
/// Removing a file-scope import alters the lexical resolution environment for every symbol
/// in the file, so a concurrent PR editing any symbol in that file can introduce a reference
/// to the removed import. Callers fail closed to file-wide dirty marking when this is `true`.
#[cfg(feature = "parse")]
pub(crate) fn has_removed_import(base_ext: &Extraction, target_ext: &Extraction) -> bool {
    if base_ext.imports.is_empty() {
        return false;
    }
    let target_specs: HashSet<&str> = target_ext
        .imports
        .iter()
        .map(|i| i.module_specifier.as_str())
        .collect();
    if base_ext.imports.iter().any(|i| {
        !i.module_specifier.is_empty() && !target_specs.contains(i.module_specifier.as_str())
    }) {
        return true;
    }
    let mut target_names: HashSet<(&str, &str)> = HashSet::new();
    for imp in &target_ext.imports {
        for name in &imp.imported_names {
            target_names.insert((imp.module_specifier.as_str(), name.as_str()));
        }
    }
    base_ext.imports.iter().any(|imp| {
        !imp.module_specifier.is_empty()
            && imp
                .imported_names
                .iter()
                .any(|name| !target_names.contains(&(imp.module_specifier.as_str(), name.as_str())))
    })
}

#[cfg(feature = "parse")]
pub(crate) fn index_unique_extracted_symbols<'a>(
    symbols: &'a [devmap_extract::model::ExtractedSymbol],
) -> HashMap<&'a str, Option<&'a devmap_extract::model::ExtractedSymbol>> {
    use devmap_extract::model::SymbolKind;
    let mut map: HashMap<&'a str, Option<&'a devmap_extract::model::ExtractedSymbol>> =
        HashMap::new();
    for sym in symbols.iter().filter(|s| s.kind != SymbolKind::File) {
        let key = if sym.qualified_name.is_empty() {
            sym.name.as_str()
        } else {
            sym.qualified_name.as_str()
        };
        map.entry(key)
            .and_modify(|slot| *slot = None)
            .or_insert(Some(sym));
    }
    map
}

#[cfg(feature = "parse")]
fn stored_symbol_key(row: &StoredSymbol) -> &str {
    if row.qualified_name.is_empty() {
        row.name.as_str()
    } else {
        row.qualified_name.as_str()
    }
}

/// Stored symbols re-measured on a merge-base text; see
/// [`respan_stored_symbols_on_base`].
#[cfg(feature = "parse")]
pub(crate) struct RespannedSymbols {
    /// Each stored symbol the base text declares, with its span there.
    pub(crate) placed: Vec<StoredSymbol>,
    /// The base text's symbols that have no stored namesake, with their spans
    /// there. The indexed commit renamed, moved or deleted them, so the graph
    /// has no node a hunk on one of them can be charged to.
    pub(crate) unplaced: Vec<StoredSymbol>,
}

/// `rows` re-measured on `base_ext`: each stored symbol with the span its
/// namesake has in the base text `base_ext` was extracted from.
///
/// A stored span is a byte range of the content the index read. When hunks are
/// measured on a different base text (a target that branched from a commit
/// older than the indexed one), those ranges name other lines, and often other
/// symbols. The base text's own extraction says where each symbol is there.
///
/// A stored symbol the base text does not declare is left out: it was added
/// after the base, so no hunk on the base text can touch it. The converse is
/// not harmless: a base symbol with no stored namesake still takes hunks, and
/// they have no row to land on. Those are returned as `unplaced`, and the
/// caller must mark the file whole when a hunk touches one.
///
/// `None` when the re-measurement cannot be trusted at all and the caller must
/// mark the file whole: the base did not parse cleanly with a grammar, or it
/// declares one of the stored names more than once.
#[cfg(feature = "parse")]
pub(crate) fn respan_stored_symbols_on_base(
    rows: &[StoredSymbol],
    base_ext: &Extraction,
) -> Option<RespannedSymbols> {
    use devmap_extract::model::{ExtractionEngine, ParseOutcome, SymbolKind};
    if !matches!(base_ext.parse_outcome, ParseOutcome::Clean)
        || !matches!(base_ext.engine, ExtractionEngine::TreeSitter { .. })
    {
        return None;
    }
    let base_map = index_unique_extracted_symbols(&base_ext.symbols);
    let mut placed = Vec::with_capacity(rows.len());
    let mut stored_keys: HashSet<&str> = HashSet::with_capacity(rows.len());
    for row in rows {
        if row.kind.eq_ignore_ascii_case("file") {
            continue;
        }
        let key = stored_symbol_key(row);
        stored_keys.insert(key);
        match base_map.get(key) {
            Some(Some(symbol)) => placed.push(StoredSymbol {
                span_start: symbol.span.start_byte,
                span_end: symbol.span.end_byte,
                ..row.clone()
            }),
            Some(None) => return None,
            None => {}
        }
    }
    let content_hash = rows.first().map_or(0, |row| row.content_hash);
    let unplaced = base_ext
        .symbols
        .iter()
        .filter(|symbol| symbol.kind != SymbolKind::File)
        .filter(|symbol| {
            let key = if symbol.qualified_name.is_empty() {
                symbol.name.as_str()
            } else {
                symbol.qualified_name.as_str()
            };
            !stored_keys.contains(key)
        })
        .map(|symbol| StoredSymbol {
            name: symbol.name.clone(),
            qualified_name: symbol.qualified_name.clone(),
            kind: format!("{:?}", symbol.kind),
            path: base_ext.file_path.clone(),
            span_start: symbol.span.start_byte,
            span_end: symbol.span.end_byte,
            is_exported: symbol.is_exported,
            content_hash,
        })
        .collect();
    Some(RespannedSymbols { placed, unplaced })
}

/// Returns `true` when `row`'s declaration changed between `base_map` and `target_map`,
/// when either side has `declaration_hash == None`, when the symbol was deleted, or when
/// the symbol key is missing or ambiguous (fail closed).
#[cfg(feature = "parse")]
pub(crate) fn symbol_declaration_changed(
    row: &StoredSymbol,
    base_map: &HashMap<&str, Option<&devmap_extract::model::ExtractedSymbol>>,
    target_map: &HashMap<&str, Option<&devmap_extract::model::ExtractedSymbol>>,
) -> bool {
    let key = stored_symbol_key(row);
    let Some(Some(b_sym)) = base_map.get(key) else {
        return true;
    };
    let Some(Some(t_sym)) = target_map.get(key) else {
        return true;
    };
    match (b_sym.declaration_hash, t_sym.declaration_hash) {
        (Some(bd), Some(td)) => bd != td,
        _ => true,
    }
}

/// Filters hunk-touched symbols using pre-computed base and target [`Extraction`]s.
#[cfg(feature = "parse")]
pub(crate) fn filter_semantically_unchanged_symbols_from_extractions<'a>(
    base_ext: &Extraction,
    target_ext: &Extraction,
    touched: Vec<&'a StoredSymbol>,
) -> Vec<&'a StoredSymbol> {
    use devmap_extract::clonesig::MIN_SIGNATURE_NODES;

    if touched.is_empty() || !is_clean_tree_sitter_pair(base_ext, target_ext) {
        return touched;
    }

    let base_map = index_unique_extracted_symbols(&base_ext.symbols);
    let target_map = index_unique_extracted_symbols(&target_ext.symbols);

    touched
        .into_iter()
        .filter(|row| {
            let key = stored_symbol_key(row);
            let Some(Some(b_sym)) = base_map.get(key) else {
                return true;
            };
            let Some(Some(t_sym)) = target_map.get(key) else {
                return true;
            };
            let decl_matches = match (b_sym.declaration_hash, t_sym.declaration_hash) {
                (Some(bd), Some(td)) => bd == td,
                _ => false,
            };
            let body_matches = match (b_sym.body_signature, t_sym.body_signature) {
                (Some(bb), Some(tb))
                    if bb.nodes >= MIN_SIGNATURE_NODES && tb.nodes >= MIN_SIGNATURE_NODES =>
                {
                    bb.exact == tb.exact
                }
                _ => false,
            };
            !(decl_matches && body_matches)
        })
        .collect()
}

/// Resolves dirty symbols when at least one diff hunk fell outside indexed symbol spans
/// (e.g. imports or newly added top-level symbols) and both sides parsed cleanly with
/// tree-sitter.
///
/// Marks only symbols whose `declaration_hash` or `body_signature` changed, symbols
/// removed in the target, or hunk-matched symbols that are not proven semantically
/// unchanged (preserving fail-closed behavior for small functions touched by a hunk).
#[cfg(feature = "parse")]
pub(crate) fn resolve_outside_span_dirty_symbols<'a>(
    base_source: &str,
    target_source: &str,
    base_ext: &Extraction,
    target_ext: &Extraction,
    rows: &'a [StoredSymbol],
    hunk_matched: &[&'a StoredSymbol],
) -> Vec<&'a StoredSymbol> {
    use devmap_extract::clonesig::MIN_SIGNATURE_NODES;
    use devmap_extract::model::SymbolKind;

    let base_map = index_unique_extracted_symbols(&base_ext.symbols);
    let target_map = index_unique_extracted_symbols(&target_ext.symbols);

    let mut base_counts: HashMap<&str, usize> = HashMap::new();
    for sym in base_ext
        .symbols
        .iter()
        .filter(|s| s.kind != SymbolKind::File)
    {
        let key = if sym.qualified_name.is_empty() {
            sym.name.as_str()
        } else {
            sym.qualified_name.as_str()
        };
        *base_counts.entry(key).or_insert(0) += 1;
    }
    let mut target_counts: HashMap<&str, usize> = HashMap::new();
    for sym in target_ext
        .symbols
        .iter()
        .filter(|s| s.kind != SymbolKind::File)
    {
        let key = if sym.qualified_name.is_empty() {
            sym.name.as_str()
        } else {
            sym.qualified_name.as_str()
        };
        *target_counts.entry(key).or_insert(0) += 1;
    }

    let matched_ptrs: HashSet<*const StoredSymbol> = hunk_matched
        .iter()
        .map(|&s| s as *const StoredSymbol)
        .collect();

    rows.iter()
        .filter(|row| !row.kind.eq_ignore_ascii_case("file"))
        .filter(|row| {
            let key = stored_symbol_key(row);
            let is_hunk_matched = matched_ptrs.contains(&(*row as *const StoredSymbol));

            let Some(base_slot) = base_map.get(key) else {
                // Not in base extraction: only keep dirty if directly overlapped by a hunk.
                return is_hunk_matched;
            };
            let Some(b_sym) = base_slot else {
                // Ambiguous duplicate key in base: dirty if hunk-matched or count changed.
                return is_hunk_matched
                    || base_counts.get(key).copied().unwrap_or(0)
                        != target_counts.get(key).copied().unwrap_or(0);
            };
            let Some(target_slot) = target_map.get(key) else {
                // Removed in target.
                return true;
            };
            let Some(t_sym) = target_slot else {
                // Became ambiguous in target (fail closed).
                return true;
            };

            if is_hunk_matched {
                // Same fail-closed rule as `filter_semantically_unchanged_symbols`:
                // only suppress when both declaration_hash and BodySignature (>= MIN_SIGNATURE_NODES) match.
                let decl_matches = match (b_sym.declaration_hash, t_sym.declaration_hash) {
                    (Some(bd), Some(td)) => bd == td,
                    _ => false,
                };
                let body_matches = match (b_sym.body_signature, t_sym.body_signature) {
                    (Some(bb), Some(tb))
                        if bb.nodes >= MIN_SIGNATURE_NODES && tb.nodes >= MIN_SIGNATURE_NODES =>
                    {
                        bb.exact == tb.exact
                    }
                    _ => false,
                };
                return !(decl_matches && body_matches);
            }

            // Not directly overlapped by any old-side hunk: check AST declaration/body drift.
            if b_sym.declaration_hash != t_sym.declaration_hash {
                return true;
            }
            if b_sym.body_signature != t_sym.body_signature {
                return true;
            }
            if b_sym.declaration_hash.is_none() || b_sym.body_signature.is_none() {
                let b_slice = base_source.get(b_sym.span.start_byte..b_sym.span.end_byte);
                let t_slice = target_source.get(t_sym.span.start_byte..t_sym.span.end_byte);
                if b_slice != t_slice {
                    return true;
                }
            }
            false
        })
        .collect()
}

/// Filters hunk-touched symbols by comparing base and target AST `declaration_hash`
/// and `BodySignature.exact` (`nodes >= MIN_SIGNATURE_NODES`).
///
/// A symbol is excluded from the dirty set ONLY when:
/// - both `base_source` and `target_source` parse cleanly with a tree-sitter grammar,
/// - the symbol resolves uniquely in both extractions,
/// - both sides carry a `declaration_hash` and they match, and
/// - both sides carry a `BodySignature` with `nodes >= MIN_SIGNATURE_NODES` and
///   identical `exact` hashes.
///
/// Symbols below `MIN_SIGNATURE_NODES`, unparsed/partial files, or ambiguous
/// matches are never suppressed (fail closed).
#[cfg(feature = "parse")]
pub fn filter_semantically_unchanged_symbols<'a>(
    rel_path: &str,
    base_source: &str,
    target_source: &str,
    touched: Vec<&'a StoredSymbol>,
) -> Vec<&'a StoredSymbol> {
    if touched.is_empty() || !devmap_extract::is_indexable_source(rel_path) {
        return touched;
    }

    let base_ext = devmap_extract::extract_file(rel_path, base_source);
    let target_ext = devmap_extract::extract_file(rel_path, target_source);
    filter_semantically_unchanged_symbols_from_extractions(&base_ext, &target_ext, touched)
}

/// Without the `parse` feature, conservatively keep all hunk-touched symbols dirty.
#[cfg(not(feature = "parse"))]
pub fn filter_semantically_unchanged_symbols<'a>(
    _rel_path: &str,
    _base_source: &str,
    _target_source: &str,
    touched: Vec<&'a StoredSymbol>,
) -> Vec<&'a StoredSymbol> {
    touched
}

/// Scoped CSR digest lookup matching resolved symbols by `(file_path_hash, name_hash)`
/// (plus leaf callee nodes with `file_path_hash == 0`), reserving the file-only match
/// strictly for file-wide fallback.
///
/// Answers from the reader's sorted hash tables (`CsrGraphReader::nodes_by_file_path_hash`
/// and `nodes_by_name_hash`), so building one costs nothing and each lookup is a binary
/// search plus the nodes it returns, where it used to hash every node of the graph into
/// three maps before the first lookup.
pub struct CsrDigestLookup<'a> {
    reader: &'a CsrGraphReader,
}

impl<'a> CsrDigestLookup<'a> {
    pub fn from_reader(reader: &'a CsrGraphReader) -> Self {
        Self { reader }
    }

    fn name_hash_of(&self, node: u32) -> u64 {
        self.reader.node(node).map_or(0, |record| record.name_hash)
    }

    fn file_path_hash_of(&self, node: u32) -> u64 {
        self.reader
            .node(node)
            .map_or(0, |record| record.file_path_hash)
    }

    pub fn matching_nodes(&self, file_path: &str, symbol_names: &[String]) -> BTreeSet<u32> {
        let mut ids = BTreeSet::new();
        if symbol_names.is_empty() {
            return ids;
        }
        let f_hash = IncrementalDigestEngine::hash_bytes(file_path.as_bytes());
        for sym in symbol_names {
            let s_hash = IncrementalDigestEngine::hash_bytes(sym.as_bytes());
            if s_hash == 0 {
                continue;
            }
            // Nodes of this file with this name: walk the shorter of the file's
            // run and the name's run and keep the nodes that carry the other
            // hash too. Both give the same set; this bounds the cost of a name
            // in a large file, or of a common name, by the smaller of the two.
            let by_file = self.reader.nodes_by_file_path_hash(f_hash);
            let by_name = self.reader.nodes_by_name_hash(s_hash);
            if by_file.len() <= by_name.len() {
                ids.extend(by_file.filter(|&node| self.name_hash_of(node) == s_hash));
            } else if f_hash != 0 {
                ids.extend(by_name.filter(|&node| self.file_path_hash_of(node) == f_hash));
            }
            // Leaf callee nodes with no file: the name's run, filtered to no file.
            ids.extend(
                self.reader
                    .nodes_by_name_hash(s_hash)
                    .filter(|&node| self.file_path_hash_of(node) == 0),
            );
        }
        ids
    }

    pub fn matching_nodes_file_wide(
        &self,
        file_path: &str,
        symbol_names: &[String],
    ) -> BTreeSet<u32> {
        let mut ids = self.matching_nodes(file_path, symbol_names);
        let f_hash = IncrementalDigestEngine::hash_bytes(file_path.as_bytes());
        ids.extend(self.reader.nodes_by_file_path_hash(f_hash));
        ids
    }
}

pub(crate) fn symbol_leaf_name(name: &str) -> &str {
    name.rsplit(['.', ':']).next().unwrap_or(name)
}

pub(crate) fn delta_target_matches_symbol(callee_target: &str, sym: &SemanticSymbolRef) -> bool {
    if sym.qualified_name.is_empty() || sym.qualified_name == sym.file_path {
        return false;
    }
    if sym.qualified_name == callee_target {
        return true;
    }
    let target_leaf = symbol_leaf_name(callee_target);
    let sym_leaf = symbol_leaf_name(&sym.qualified_name);
    !target_leaf.is_empty() && sym_leaf == target_leaf
}

/// Compares two dirty-node bitmaps against a shared [`CsrGraphReader`] for direct
/// overlaps and 1-hop caller/callee adjacency.
#[allow(clippy::too_many_arguments)]
pub fn compare_dirty_bitmaps_with_csr(
    target_a: &str,
    target_b: &str,
    base_head_sha: Option<String>,
    bits_a: &RoaringBitmap,
    syms_a: &HashMap<u32, SemanticSymbolRef>,
    bits_b: &RoaringBitmap,
    syms_b: &HashMap<u32, SemanticSymbolRef>,
    csr: &CsrGraphReader,
    limit: usize,
    truncated: bool,
) -> SemanticConflictsReport {
    let empty_delta = TargetConflictDelta::default();
    compare_dirty_bitmaps_with_csr_and_deltas(
        target_a,
        target_b,
        base_head_sha,
        None,
        None,
        bits_a,
        syms_a,
        &empty_delta,
        bits_b,
        syms_b,
        &empty_delta,
        csr,
        limit,
        truncated,
        None,
    )
}

/// Compares two dirty-node bitmaps and overlay delta symbol/edge sets against a shared
/// [`CsrGraphReader`] for direct overlaps, path-level add/add collisions, and 1-hop
/// caller/callee adjacency (including newly added files and newly added call edges).
#[allow(clippy::too_many_arguments)]
pub fn compare_dirty_bitmaps_with_csr_and_deltas(
    target_a: &str,
    target_b: &str,
    base_head_sha: Option<String>,
    merge_base_a: Option<String>,
    merge_base_b: Option<String>,
    bits_a: &RoaringBitmap,
    syms_a: &HashMap<u32, SemanticSymbolRef>,
    delta_a: &TargetConflictDelta,
    bits_b: &RoaringBitmap,
    syms_b: &HashMap<u32, SemanticSymbolRef>,
    delta_b: &TargetConflictDelta,
    csr: &CsrGraphReader,
    limit: usize,
    truncated: bool,
    diagnostic_note: Option<String>,
) -> SemanticConflictsReport {
    let cap = limit.clamp(1, MAX_SEMANTIC_CONFLICTS_LIMIT);
    let resolve_sym = |nid: u32,
                       primary: &HashMap<u32, SemanticSymbolRef>,
                       secondary: &HashMap<u32, SemanticSymbolRef>| {
        primary
            .get(&nid)
            .or_else(|| secondary.get(&nid))
            .cloned()
            .unwrap_or_else(|| SemanticSymbolRef {
                file_path: String::new(),
                qualified_name: format!("node#{nid}"),
            })
    };

    let mut direct_overlap = 0usize;
    let mut linked_1hop = 0usize;
    let mut direct_set: BTreeSet<SemanticSymbolRef> = BTreeSet::new();
    let mut link_set: BTreeSet<SemanticSymbolLink> = BTreeSet::new();

    if !bits_a.is_empty() && !bits_b.is_empty() {
        let vec_a = bits_a.to_vec();
        let vec_b = bits_b.to_vec();

        for &u in &vec_a {
            if bits_b.contains(u) {
                direct_overlap += 1;
                direct_set.insert(resolve_sym(u, syms_a, syms_b));
            }
            for &target in csr.outgoing_edges(u) {
                if target != u && bits_b.contains(target) {
                    linked_1hop += 1;
                    let caller = resolve_sym(u, syms_a, syms_b);
                    let callee = resolve_sym(target, syms_b, syms_a);
                    link_set.insert(SemanticSymbolLink {
                        caller_file: caller.file_path,
                        caller_symbol: caller.qualified_name,
                        callee_file: callee.file_path,
                        callee_symbol: callee.qualified_name,
                    });
                }
            }
        }
        for &v in &vec_b {
            for &target in csr.outgoing_edges(v) {
                if target != v && bits_a.contains(target) {
                    linked_1hop += 1;
                    let caller = resolve_sym(v, syms_b, syms_a);
                    let callee = resolve_sym(target, syms_a, syms_b);
                    link_set.insert(SemanticSymbolLink {
                        caller_file: caller.file_path,
                        caller_symbol: caller.qualified_name,
                        callee_file: callee.file_path,
                        callee_symbol: callee.qualified_name,
                    });
                }
            }
        }
    }

    // Path-level add/add collisions between targets.
    for path in delta_a.added_files.intersection(&delta_b.added_files) {
        if direct_set.insert(SemanticSymbolRef {
            file_path: path.clone(),
            qualified_name: path.clone(),
        }) {
            direct_overlap += 1;
        }
    }

    // Direct overlaps on delta-extracted symbols (e.g. concurrent new definitions).
    for sym in delta_a.delta_symbols.intersection(&delta_b.delta_symbols) {
        if direct_set.insert(sym.clone()) {
            direct_overlap += 1;
        }
    }

    // Merge delta call edges against base CSR dirty symbols and delta symbols of the
    // opposite target.
    if !delta_a.delta_call_edges.is_empty() {
        let mut dirty_syms_b: Vec<&SemanticSymbolRef> = syms_b.values().collect();
        dirty_syms_b.extend(delta_b.delta_symbols.iter());
        for edge in &delta_a.delta_call_edges {
            for callee in &dirty_syms_b {
                if callee.file_path == edge.caller_file
                    && symbol_leaf_name(&callee.qualified_name)
                        == symbol_leaf_name(&edge.caller_symbol)
                {
                    continue;
                }
                if delta_target_matches_symbol(&edge.callee_target, callee)
                    && link_set.insert(SemanticSymbolLink {
                        caller_file: edge.caller_file.clone(),
                        caller_symbol: edge.caller_symbol.clone(),
                        callee_file: callee.file_path.clone(),
                        callee_symbol: callee.qualified_name.clone(),
                    })
                {
                    linked_1hop += 1;
                }
            }
        }
    }
    if !delta_b.delta_call_edges.is_empty() {
        let mut dirty_syms_a: Vec<&SemanticSymbolRef> = syms_a.values().collect();
        dirty_syms_a.extend(delta_a.delta_symbols.iter());
        for edge in &delta_b.delta_call_edges {
            for callee in &dirty_syms_a {
                if callee.file_path == edge.caller_file
                    && symbol_leaf_name(&callee.qualified_name)
                        == symbol_leaf_name(&edge.caller_symbol)
                {
                    continue;
                }
                if delta_target_matches_symbol(&edge.callee_target, callee)
                    && link_set.insert(SemanticSymbolLink {
                        caller_file: edge.caller_file.clone(),
                        caller_symbol: edge.caller_symbol.clone(),
                        callee_file: callee.file_path.clone(),
                        callee_symbol: callee.qualified_name.clone(),
                    })
                {
                    linked_1hop += 1;
                }
            }
        }
    }

    let has_conflicts = direct_overlap > 0 || linked_1hop > 0;
    let status = if has_conflicts { "conflicts" } else { "clean" };
    let relation = if direct_overlap > 0 {
        Some("same_csr_node".to_string())
    } else if linked_1hop > 0 {
        Some("caller_callee_1hop".to_string())
    } else {
        None
    };

    let direct_truncated = direct_set.len() > cap;
    let links_truncated = link_set.len() > cap;
    let direct_symbols: Vec<SemanticSymbolRef> = direct_set.into_iter().take(cap).collect();
    let caller_callee_links: Vec<SemanticSymbolLink> = link_set.into_iter().take(cap).collect();

    SemanticConflictsReport {
        index_state: IndexState::Ready,
        recovery_action: None,
        source_freshness: SourceFreshness::default(),
        target_a: target_a.to_string(),
        target_b: target_b.to_string(),
        base_head_sha,
        merge_base_a,
        merge_base_b,
        status: status.to_string(),
        verified: true,
        csr_graph_available: true,
        csr_generation: Some(csr.generation()),
        degraded_reason: None,
        diagnostic_note,
        has_conflicts: Some(has_conflicts),
        relation,
        direct_dirty_node_overlap: direct_overlap,
        caller_callee_linked_nodes: linked_1hop,
        direct_symbols,
        caller_callee_links,
        diagnostics_truncated: direct_truncated || links_truncated,
        truncated,
    }
}

// ---------------------------------------------------------------------------
// Roaring Bitmap Implementation (No external dependency)
// ---------------------------------------------------------------------------

const ARRAY_LIMIT: usize = 4096;
const BITSET_WORDS: usize = 1024; // 1024 * 64 = 65536 bits

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum Container {
    Array(Vec<u16>),
    Bitset(Vec<u64>),
}

impl Container {
    fn new_array() -> Self {
        Container::Array(Vec::new())
    }

    fn insert(&mut self, val: u16) -> bool {
        match self {
            Container::Array(arr) => match arr.binary_search(&val) {
                Ok(_) => false,
                Err(idx) => {
                    arr.insert(idx, val);
                    if arr.len() > ARRAY_LIMIT {
                        let mut words = vec![0u64; BITSET_WORDS];
                        for &v in arr.iter() {
                            let w = (v as usize) / 64;
                            let b = (v as usize) % 64;
                            words[w] |= 1u64 << b;
                        }
                        *self = Container::Bitset(words);
                    }
                    true
                }
            },
            Container::Bitset(words) => {
                let w = (val as usize) / 64;
                let b = (val as usize) % 64;
                let mask = 1u64 << b;
                if words[w] & mask == 0 {
                    words[w] |= mask;
                    true
                } else {
                    false
                }
            }
        }
    }

    fn remove(&mut self, val: u16) -> bool {
        match self {
            Container::Array(arr) => {
                if let Ok(idx) = arr.binary_search(&val) {
                    arr.remove(idx);
                    true
                } else {
                    false
                }
            }
            Container::Bitset(words) => {
                let w = (val as usize) / 64;
                let b = (val as usize) % 64;
                let mask = 1u64 << b;
                if words[w] & mask != 0 {
                    words[w] &= !mask;
                    true
                } else {
                    false
                }
            }
        }
    }

    fn contains(&self, val: u16) -> bool {
        match self {
            Container::Array(arr) => arr.binary_search(&val).is_ok(),
            Container::Bitset(words) => {
                let w = (val as usize) / 64;
                let b = (val as usize) % 64;
                (words[w] & (1u64 << b)) != 0
            }
        }
    }

    fn cardinality(&self) -> usize {
        match self {
            Container::Array(arr) => arr.len(),
            Container::Bitset(words) => words.iter().map(|w| w.count_ones() as usize).sum(),
        }
    }

    fn for_each<F>(&self, high: u16, f: &mut F)
    where
        F: FnMut(u32),
    {
        let prefix = (high as u32) << 16;
        match self {
            Container::Array(arr) => {
                for &low in arr {
                    f(prefix | (low as u32));
                }
            }
            Container::Bitset(words) => {
                for (w_idx, &word) in words.iter().enumerate() {
                    if word != 0 {
                        let mut temp = word;
                        let base_low = (w_idx as u32) * 64;
                        while temp != 0 {
                            let tz = temp.trailing_zeros();
                            f(prefix | (base_low + tz));
                            temp &= temp - 1;
                        }
                    }
                }
            }
        }
    }
}

/// Roaring Bitmap for efficient integer set tracking across sparse and dense ID ranges.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RoaringBitmap {
    chunks: Vec<(u16, Container)>,
}

impl RoaringBitmap {
    pub fn new() -> Self {
        Self { chunks: Vec::new() }
    }

    pub fn insert(&mut self, val: u32) -> bool {
        let high = (val >> 16) as u16;
        let low = (val & 0xFFFF) as u16;

        match self.chunks.binary_search_by_key(&high, |(h, _)| *h) {
            Ok(idx) => self.chunks[idx].1.insert(low),
            Err(idx) => {
                let mut container = Container::new_array();
                container.insert(low);
                self.chunks.insert(idx, (high, container));
                true
            }
        }
    }

    pub fn remove(&mut self, val: u32) -> bool {
        let high = (val >> 16) as u16;
        let low = (val & 0xFFFF) as u16;

        if let Ok(idx) = self.chunks.binary_search_by_key(&high, |(h, _)| *h) {
            let removed = self.chunks[idx].1.remove(low);
            if self.chunks[idx].1.cardinality() == 0 {
                self.chunks.remove(idx);
            }
            removed
        } else {
            false
        }
    }

    pub fn contains(&self, val: u32) -> bool {
        let high = (val >> 16) as u16;
        let low = (val & 0xFFFF) as u16;

        if let Ok(idx) = self.chunks.binary_search_by_key(&high, |(h, _)| *h) {
            self.chunks[idx].1.contains(low)
        } else {
            false
        }
    }

    pub fn len(&self) -> usize {
        self.chunks.iter().map(|(_, c)| c.cardinality()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn to_vec(&self) -> Vec<u32> {
        let mut result = Vec::with_capacity(self.len());
        for (high, container) in &self.chunks {
            container.for_each(*high, &mut |val| result.push(val));
        }
        result
    }
}

// ---------------------------------------------------------------------------
// Worktree Delta Overlay Models
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayEdge {
    pub source: String,
    pub target: String,
    pub kind: String,
    pub confidence: u8,
}

/// Ephemeral overlay containing uncommitted worktree changes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeOverlay {
    pub worktree_id: String,
    pub generation: u64,
    /// Explicitly deleted files.
    pub tombstoned_files: HashSet<PathBuf>,
    /// Explicitly deleted symbols.
    pub tombstoned_symbols: HashSet<String>,
    /// Roaring bitmap of dirty node IDs needing re-indexing/invalidation.
    pub dirty_nodes: RoaringBitmap,
    /// Map of file path to Blake3 CAS hash or CAS_TOMBSTONE.
    pub modified_files: HashMap<PathBuf, String>,
    /// Modified or newly added AST extractions in the worktree.
    pub added_extractions: HashMap<String, Extraction>,
    /// Added or modified dependency edges in the worktree.
    pub delta_edges: Vec<OverlayEdge>,
    /// Per-path tombstoned symbol qualified names so individual paths can be
    /// re-patched or cleared without a full overlay rebuild.
    #[serde(default)]
    tombstoned_symbols_by_path: HashMap<String, Vec<String>>,
    /// Reference counts for path-owned symbol tombstones (handles the edge case
    /// where two paths ever tombstone the same qualified name).
    #[serde(default)]
    tombstoned_symbol_counts: HashMap<String, usize>,
    /// Per-path delta edges tagged with an insertion sequence number matching
    /// SQLite's `delta_edges ORDER BY id` order.
    #[serde(default)]
    delta_edges_by_path: HashMap<String, (u64, Vec<OverlayEdge>)>,
    /// Monotonic sequence counter for `delta_edges_by_path`.
    #[serde(default)]
    delta_edges_seq: u64,
}

impl WorktreeOverlay {
    pub fn new(worktree_id: impl Into<String>, generation: u64) -> Self {
        Self {
            worktree_id: worktree_id.into(),
            generation,
            tombstoned_files: HashSet::new(),
            tombstoned_symbols: HashSet::new(),
            dirty_nodes: RoaringBitmap::new(),
            modified_files: HashMap::new(),
            added_extractions: HashMap::new(),
            delta_edges: Vec::new(),
            tombstoned_symbols_by_path: HashMap::new(),
            tombstoned_symbol_counts: HashMap::new(),
            delta_edges_by_path: HashMap::new(),
            delta_edges_seq: 0,
        }
    }

    /// Mark a file as deleted in the ephemeral worktree.
    pub fn mark_file_tombstone(&mut self, path: impl Into<PathBuf>, dirty_node_id: Option<u32>) {
        let pb = path.into();
        self.tombstoned_files.insert(pb.clone());
        self.modified_files.insert(pb, CAS_TOMBSTONE.to_string());
        if let Some(id) = dirty_node_id {
            self.dirty_nodes.insert(id);
        }
    }

    /// Mark a symbol as deleted in the ephemeral worktree.
    pub fn mark_symbol_tombstone(
        &mut self,
        symbol_id: impl Into<String>,
        dirty_node_id: Option<u32>,
    ) {
        let sym = symbol_id.into();
        self.tombstoned_symbols.insert(sym);
        if let Some(id) = dirty_node_id {
            self.dirty_nodes.insert(id);
        }
    }

    /// Record a modified file with its new Blake3 CAS hash.
    pub fn record_modified_file(
        &mut self,
        path: impl Into<PathBuf>,
        cas_hash: impl Into<String>,
        dirty_node_id: Option<u32>,
    ) {
        let pb = path.into();
        let hash = cas_hash.into();
        self.tombstoned_files.remove(&pb);
        self.modified_files.insert(pb, hash);
        if let Some(id) = dirty_node_id {
            self.dirty_nodes.insert(id);
        }
    }

    /// Add an extracted AST for a new or modified symbol.
    pub fn record_extraction(
        &mut self,
        symbol_id: impl Into<String>,
        extraction: Extraction,
        node_id: u32,
    ) {
        let sym = symbol_id.into();
        self.tombstoned_symbols.remove(&sym);
        self.added_extractions.insert(sym, extraction);
        self.dirty_nodes.insert(node_id);
    }

    /// Add an edge into the delta overlay.
    pub fn add_edge(&mut self, edge: OverlayEdge) {
        self.delta_edges.push(edge);
    }

    fn clear_path_tombstoned_symbols(&mut self, path: &str) {
        let Some(old_syms) = self.tombstoned_symbols_by_path.remove(path) else {
            return;
        };
        for sym in old_syms {
            if let Some(count) = self.tombstoned_symbol_counts.get_mut(&sym) {
                if *count <= 1 {
                    self.tombstoned_symbol_counts.remove(&sym);
                    self.tombstoned_symbols.remove(&sym);
                } else {
                    *count -= 1;
                }
            } else {
                self.tombstoned_symbols.remove(&sym);
            }
        }
    }

    fn set_path_tombstoned_symbols(&mut self, path: &str, symbols: Vec<String>) {
        self.clear_path_tombstoned_symbols(path);
        if symbols.is_empty() {
            return;
        }
        for sym in &symbols {
            *self
                .tombstoned_symbol_counts
                .entry(sym.clone())
                .or_insert(0) += 1;
            self.tombstoned_symbols.insert(sym.clone());
        }
        self.tombstoned_symbols_by_path
            .insert(path.to_string(), symbols);
    }

    /// Replace the tracked delta edges for `path` with `edges`, assigning the
    /// next insertion sequence number so [`Self::rebuild_delta_edges`] matches
    /// SQLite's `delta_edges ORDER BY id` order.
    pub fn set_path_edges(&mut self, path: &str, edges: Vec<OverlayEdge>) {
        if edges.is_empty() {
            self.delta_edges_by_path.remove(path);
        } else {
            self.delta_edges_seq += 1;
            let seq = self.delta_edges_seq;
            self.delta_edges_by_path
                .insert(path.to_string(), (seq, edges));
        }
    }

    /// Append one edge belonging to `path` during initial snapshot loading
    /// (where edges already arrive in `ORDER BY id` order).
    pub fn append_snapshot_edge(&mut self, path: &str, edge: OverlayEdge) {
        if let Some((_, list)) = self.delta_edges_by_path.get_mut(path) {
            list.push(edge.clone());
        } else {
            self.delta_edges_seq += 1;
            let seq = self.delta_edges_seq;
            self.delta_edges_by_path
                .insert(path.to_string(), (seq, vec![edge.clone()]));
        }
        self.delta_edges.push(edge);
    }

    /// Rebuild the flat `delta_edges` vector from per-path edges in sequence
    /// order. Call once after a single-file or batch patch.
    pub fn rebuild_delta_edges(&mut self) {
        let mut entries: Vec<(u64, &Vec<OverlayEdge>)> = self
            .delta_edges_by_path
            .values()
            .map(|(seq, edges)| (*seq, edges))
            .collect();
        entries.sort_unstable_by_key(|(seq, _)| *seq);
        let total: usize = entries.iter().map(|(_, edges)| edges.len()).sum();
        let mut flat = Vec::with_capacity(total);
        for (_, edges) in entries {
            flat.extend(edges.iter().cloned());
        }
        self.delta_edges = flat;
    }

    /// Incrementally patch `path` as an upserted (modified or added) file.
    ///
    /// Call [`Self::rebuild_delta_edges`] after finishing a single-file or
    /// batch update so `self.delta_edges` reflects the updated per-path edges.
    pub fn patch_upserted_file(
        &mut self,
        path: &str,
        cas_hash: String,
        extraction: Extraction,
        base_symbols: Option<&BTreeSet<String>>,
        edges: Vec<OverlayEdge>,
    ) {
        let pb = PathBuf::from(path);
        self.tombstoned_files.remove(&pb);
        self.modified_files.insert(pb, cas_hash);
        let removed_syms: Vec<String> = match base_symbols {
            Some(base_syms) if !base_syms.is_empty() => {
                let current_symbols: HashSet<&str> = extraction
                    .symbols
                    .iter()
                    .map(|s| s.qualified_name.as_str())
                    .collect();
                base_syms
                    .iter()
                    .filter(|sym| !current_symbols.contains(sym.as_str()))
                    .cloned()
                    .collect()
            }
            _ => Vec::new(),
        };
        self.set_path_tombstoned_symbols(path, removed_syms);
        self.added_extractions.insert(path.to_string(), extraction);
        self.set_path_edges(path, edges);
    }

    /// Incrementally patch `path` as a tombstoned (deleted) file.
    ///
    /// Call [`Self::rebuild_delta_edges`] after finishing a single-file or
    /// batch update.
    pub fn patch_tombstoned_file(
        &mut self,
        path: &str,
        tombstone_marker: String,
        base_symbols: Option<&BTreeSet<String>>,
    ) {
        let pb = PathBuf::from(path);
        self.tombstoned_files.insert(pb.clone());
        self.modified_files.insert(pb, tombstone_marker);
        self.added_extractions.remove(path);
        let removed_syms: Vec<String> = base_symbols
            .map(|syms| syms.iter().cloned().collect())
            .unwrap_or_default();
        self.set_path_tombstoned_symbols(path, removed_syms);
        self.delta_edges_by_path.remove(path);
    }

    /// Incrementally remove `path` from the overlay when it has been reverted
    /// to match the base snapshot.
    ///
    /// Call [`Self::rebuild_delta_edges`] after finishing a single-file or
    /// batch update.
    pub fn clear_path(&mut self, path: &str) {
        let pb = PathBuf::from(path);
        self.tombstoned_files.remove(&pb);
        self.modified_files.remove(&pb);
        self.added_extractions.remove(path);
        self.clear_path_tombstoned_symbols(path);
        self.delta_edges_by_path.remove(path);
    }

    /// Query whether a file is deleted in this worktree overlay.
    pub fn is_file_tombstoned(&self, path: &Path) -> bool {
        self.tombstoned_files.contains(path)
            || self
                .modified_files
                .get(path)
                .map(|h| h == CAS_TOMBSTONE)
                .unwrap_or(false)
    }

    /// The tombstoned paths that were refused, not deleted, with the reason.
    pub fn refusals(&self) -> impl Iterator<Item = (&str, &str)> {
        self.modified_files.iter().filter_map(|(path, marker)| {
            Some((path.to_str()?, marker.strip_prefix(CAS_REFUSED_PREFIX)?))
        })
    }

    /// How many tombstoned paths are deletions, leaving out the refused ones.
    pub fn deleted_count(&self) -> usize {
        self.tombstoned_files.len() - self.refusals().count()
    }

    /// Query whether a symbol is deleted in this worktree overlay.
    pub fn is_symbol_tombstoned(&self, symbol_id: &str) -> bool {
        self.tombstoned_symbols.contains(symbol_id)
    }

    /// Query whether a node ID is flagged dirty in the Roaring Bitmap.
    pub fn is_node_dirty(&self, node_id: u32) -> bool {
        self.dirty_nodes.contains(node_id)
    }

    /// Resolve a file's effective CAS hash, overlaying worktree changes over base storage.
    pub fn resolve_file<'a>(&'a self, path: &Path, base_hash: Option<&'a str>) -> Option<&'a str> {
        if self.is_file_tombstoned(path) {
            None
        } else {
            self.modified_files
                .get(path)
                .map(String::as_str)
                .or(base_hash)
        }
    }
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// The previous `CsrDigestLookup`, which hashed every node into three maps,
    /// kept as the oracle the table-backed lookup must agree with.
    struct HashMapOracle {
        by_file_and_name: HashMap<(u64, u64), Vec<u32>>,
        by_name_zero_file: HashMap<u64, Vec<u32>>,
        by_file_hash: HashMap<u64, Vec<u32>>,
    }

    impl HashMapOracle {
        pub fn from_reader(reader: &CsrGraphReader) -> Self {
            let mut by_file_and_name: HashMap<(u64, u64), Vec<u32>> = HashMap::new();
            let mut by_name_zero_file: HashMap<u64, Vec<u32>> = HashMap::new();
            let mut by_file_hash: HashMap<u64, Vec<u32>> = HashMap::new();
            for idx in 0..reader.node_count() {
                let node_id = idx as u32;
                if let Some(rec) = reader.node(node_id) {
                    if rec.file_path_hash != 0 {
                        by_file_hash
                            .entry(rec.file_path_hash)
                            .or_default()
                            .push(rec.node_id);
                        if rec.name_hash != 0 {
                            by_file_and_name
                                .entry((rec.file_path_hash, rec.name_hash))
                                .or_default()
                                .push(rec.node_id);
                        }
                    } else if rec.name_hash != 0 {
                        by_name_zero_file
                            .entry(rec.name_hash)
                            .or_default()
                            .push(rec.node_id);
                    }
                }
            }
            Self {
                by_file_and_name,
                by_name_zero_file,
                by_file_hash,
            }
        }

        pub fn matching_nodes(&self, file_path: &str, symbol_names: &[String]) -> BTreeSet<u32> {
            let mut ids = BTreeSet::new();
            if symbol_names.is_empty() {
                return ids;
            }
            let f_hash = IncrementalDigestEngine::hash_bytes(file_path.as_bytes());
            for sym in symbol_names {
                let s_hash = IncrementalDigestEngine::hash_bytes(sym.as_bytes());
                if let Some(list) = self.by_file_and_name.get(&(f_hash, s_hash)) {
                    ids.extend(list.iter().copied());
                }
                if let Some(list) = self.by_name_zero_file.get(&s_hash) {
                    ids.extend(list.iter().copied());
                }
            }
            ids
        }

        pub fn matching_nodes_file_wide(
            &self,
            file_path: &str,
            symbol_names: &[String],
        ) -> BTreeSet<u32> {
            let mut ids = self.matching_nodes(file_path, symbol_names);
            let f_hash = IncrementalDigestEngine::hash_bytes(file_path.as_bytes());
            if let Some(list) = self.by_file_hash.get(&f_hash) {
                ids.extend(list.iter().copied());
            }
            ids
        }
    }

    /// `CsrDigestLookup` over the sorted hash tables returns exactly what the
    /// map-building implementation it replaced returned, for every file and
    /// name in a graph with shared names across files, leaf nodes with no
    /// file, nodes with no name, a name longer-run than its file and the
    /// reverse, and names and files the graph does not have.
    #[test]
    fn csr_digest_lookup_matches_the_map_building_lookup_it_replaced() {
        use devmap_store::{CsrGraphWriter, CsrNodeRecord};
        let files = ["src/a.rs", "src/b.rs", "src/c.rs", ""];
        let names = ["alpha", "beta", "gamma", "new", "x::alpha", ""];
        let mut writer = CsrGraphWriter::new(3);
        let mut state = 0x2545_F491_4F6C_DD1D_u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for _ in 0..600 {
            // Skewed so "new" and "src/a.rs" have long runs.
            let file = files[(next() % 7).min(3) as usize];
            let name = names[(next() % 9).min(5) as usize];
            let hash = |s: &str| {
                if s.is_empty() {
                    0
                } else {
                    IncrementalDigestEngine::hash_bytes(s.as_bytes())
                }
            };
            writer.add_node(CsrNodeRecord {
                name_hash: hash(name),
                file_path_hash: hash(file),
                ..CsrNodeRecord::default()
            });
        }
        let reader = CsrGraphReader::from_bytes(writer.build().unwrap()).unwrap();
        let oracle = HashMapOracle::from_reader(&reader);
        let lookup = CsrDigestLookup::from_reader(&reader);

        let query_files = ["src/a.rs", "src/b.rs", "src/c.rs", "", "src/absent.rs"];
        let query_names: Vec<Vec<String>> = vec![
            vec![],
            vec!["alpha".into()],
            vec!["new".into(), "beta".into()],
            vec!["gamma".into(), "x::alpha".into(), "absent".into()],
            vec!["".into()],
            names.iter().map(|n| n.to_string()).collect(),
        ];
        let mut non_empty = 0;
        for file in query_files {
            for symbols in &query_names {
                let want = oracle.matching_nodes(file, symbols);
                assert_eq!(
                    lookup.matching_nodes(file, symbols),
                    want,
                    "{file:?} {symbols:?}"
                );
                non_empty += usize::from(!want.is_empty());
                assert_eq!(
                    lookup.matching_nodes_file_wide(file, symbols),
                    oracle.matching_nodes_file_wide(file, symbols),
                    "file-wide {file:?} {symbols:?}"
                );
            }
        }
        assert!(
            non_empty > 10,
            "the fixture must exercise matches, got {non_empty}"
        );
    }

    #[test]
    fn test_roaring_bitmap_sparse_and_dense() {
        let mut bitmap = RoaringBitmap::new();
        assert!(bitmap.is_empty());

        // Insert sparse elements
        assert!(bitmap.insert(10));
        assert!(bitmap.insert(42));
        assert!(bitmap.insert(70_000)); // Second chunk (high=1)
        assert!(!bitmap.insert(10)); // Duplicate

        assert_eq!(bitmap.len(), 3);
        assert!(bitmap.contains(10));
        assert!(bitmap.contains(42));
        assert!(bitmap.contains(70_000));
        assert!(!bitmap.contains(100));

        // Density threshold transition (> 4096 entries in a chunk)
        for i in 1000..6000 {
            bitmap.insert(i);
        }
        assert!(bitmap.len() >= 5000);
        assert!(bitmap.contains(1500));
        assert!(bitmap.contains(5999));
        assert!(!bitmap.contains(6001));

        // Removal
        assert!(bitmap.remove(1500));
        assert!(!bitmap.contains(1500));
        assert!(!bitmap.remove(1500));

        let vec = bitmap.to_vec();
        assert!(vec.contains(&10));
        assert!(vec.contains(&70_000));
        assert!(!vec.contains(&1500));
    }

    #[test]
    fn test_worktree_overlay_tombstone_precedence() {
        let mut overlay = WorktreeOverlay::new("wt-test-1", 1);
        let path = PathBuf::from("src/foo.rs");
        let base_hash = "b3_0123456789abcdef";

        // Baseline: file not in overlay, resolves to base hash
        assert_eq!(
            overlay.resolve_file(&path, Some(base_hash)),
            Some(base_hash)
        );

        // Mark file with tombstone
        overlay.mark_file_tombstone(&path, Some(101));
        assert!(overlay.is_file_tombstoned(&path));
        assert!(overlay.is_node_dirty(101));
        assert_eq!(overlay.resolve_file(&path, Some(base_hash)), None);

        // Modify file with new hash
        let new_hash = "b3_fedcba9876543210";
        overlay.record_modified_file(&path, new_hash, Some(101));
        assert!(!overlay.is_file_tombstoned(&path));
        assert_eq!(overlay.resolve_file(&path, Some(base_hash)), Some(new_hash));
    }

    #[test]
    fn test_worktree_overlay_symbols_and_edges() {
        let mut overlay = WorktreeOverlay::new("wt-test-2", 2);
        overlay.mark_symbol_tombstone("sym_deleted", Some(202));
        assert!(overlay.is_symbol_tombstoned("sym_deleted"));
        assert!(overlay.is_node_dirty(202));

        overlay.add_edge(OverlayEdge {
            source: "sym_a".to_string(),
            target: "sym_b".to_string(),
            kind: "calls".to_string(),
            confidence: 95,
        });
        assert_eq!(overlay.delta_edges.len(), 1);
        assert_eq!(overlay.delta_edges[0].kind, "calls");
    }

    #[cfg(feature = "parse")]
    #[test]
    fn filter_semantically_unchanged_excludes_comment_only_edits_and_keeps_logic_or_small() {
        let base_src = r#"
pub fn big_fn(items: &[i64], factor: i64) -> i64 {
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

pub fn tiny_fn(x: i64) -> i64 {
    x + 1
}
"#;
        let comment_only_target = r#"
pub fn big_fn(items: &[i64], factor: i64) -> i64 {
    // Pure comment and whitespace edit inside indexed function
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

pub fn tiny_fn(x: i64) -> i64 {
    // Comment in tiny function (< MIN_SIGNATURE_NODES)
    x + 1
}
"#;
        let logic_edit_target = base_src.replace("return 1000;", "return 2000;");

        let ext = devmap_extract::extract_file("src/lib.rs", base_src);
        let stored: Vec<StoredSymbol> = ext
            .symbols
            .iter()
            .filter(|s| s.kind != devmap_extract::model::SymbolKind::File)
            .map(|s| StoredSymbol {
                name: s.name.clone(),
                qualified_name: s.qualified_name.clone(),
                kind: format!("{:?}", s.kind),
                path: "src/lib.rs".to_string(),
                span_start: s.span.start_byte,
                span_end: s.span.end_byte,
                is_exported: s.is_exported,
                content_hash: 0,
            })
            .collect();
        let big_sym = stored.iter().find(|s| s.name == "big_fn").unwrap();
        let tiny_sym = stored.iter().find(|s| s.name == "tiny_fn").unwrap();

        // Pure comment/whitespace edit on big_fn -> excluded (zero dirty symbols).
        let filtered_big = filter_semantically_unchanged_symbols(
            "src/lib.rs",
            base_src,
            comment_only_target,
            vec![big_sym],
        );
        assert!(
            filtered_big.is_empty(),
            "comment-only edit inside indexed function must produce zero dirty symbols"
        );

        // Small function (< MIN_SIGNATURE_NODES) -> never suppressed.
        let filtered_tiny = filter_semantically_unchanged_symbols(
            "src/lib.rs",
            base_src,
            comment_only_target,
            vec![tiny_sym],
        );
        assert_eq!(filtered_tiny.len(), 1);

        // Logic edit on big_fn -> stays dirty.
        let filtered_logic = filter_semantically_unchanged_symbols(
            "src/lib.rs",
            base_src,
            &logic_edit_target,
            vec![big_sym],
        );
        assert_eq!(filtered_logic.len(), 1);

        // Parse error on target -> fails closed (keeps dirty).
        let broken_target = "pub fn big_fn( { {{{{";
        let filtered_broken = filter_semantically_unchanged_symbols(
            "src/lib.rs",
            base_src,
            broken_target,
            vec![big_sym],
        );
        assert_eq!(filtered_broken.len(), 1);
    }

    #[test]
    fn resolve_hunk_touched_symbols_detailed_distinguishes_outside_span_and_unparsed() {
        let base_src = "use std::fmt;\n\npub fn alpha() -> i32 {\n    1\n}\n\npub fn beta() -> i32 {\n    2\n}\n";
        let alpha_start = base_src.find("pub fn alpha").unwrap();
        let alpha_end = base_src[alpha_start..].find('}').unwrap() + alpha_start + 1;
        let beta_start = base_src.find("pub fn beta").unwrap();
        let beta_end = base_src[beta_start..].find('}').unwrap() + beta_start + 1;

        let symbols = vec![
            StoredSymbol {
                name: "alpha".to_string(),
                qualified_name: "alpha".to_string(),
                kind: "Function".to_string(),
                path: "src/lib.rs".to_string(),
                span_start: alpha_start,
                span_end: alpha_end,
                is_exported: true,
                content_hash: 0,
            },
            StoredSymbol {
                name: "beta".to_string(),
                qualified_name: "beta".to_string(),
                kind: "Function".to_string(),
                path: "src/lib.rs".to_string(),
                span_start: beta_start,
                span_end: beta_end,
                is_exported: true,
                content_hash: 0,
            },
        ];

        // 1. Partial-span modified hunk (covers line 1 import + line 3 alpha header):
        //    returns matched=[alpha], has_outside_span=true, has_unparsed=false.
        let partial = resolve_hunk_touched_symbols_detailed(
            base_src,
            &symbols,
            &[OldSideHunk::Modified(OldLineRange { start: 1, end: 3 })],
        );
        assert_eq!(partial.matched.len(), 1);
        assert_eq!(partial.matched[0].name, "alpha");
        assert!(partial.has_outside_span);
        assert!(!partial.has_unparsed);
        assert!(resolve_hunk_touched_symbols(
            base_src,
            &symbols,
            &[OldSideHunk::Modified(OldLineRange { start: 1, end: 3 })],
        )
        .is_none());

        // 2. Outside-span insertion (after line 1 import, plus inside beta):
        //    returns matched=[beta], has_outside_span=true, has_unparsed=false.
        let outside_insert = resolve_hunk_touched_symbols_detailed(
            base_src,
            &symbols,
            &[
                OldSideHunk::Insertion { after: 1 },
                OldSideHunk::Modified(OldLineRange { start: 8, end: 8 }),
            ],
        );
        assert_eq!(outside_insert.matched.len(), 1);
        assert_eq!(outside_insert.matched[0].name, "beta");
        assert!(outside_insert.has_outside_span);
        assert!(!outside_insert.has_unparsed);

        // 3. Pure outside-span insertion at top of file (after line 0):
        //    returns matched=[], has_outside_span=true, has_unparsed=false.
        let top_insert = resolve_hunk_touched_symbols_detailed(
            base_src,
            &symbols,
            &[OldSideHunk::Insertion { after: 0 }],
        );
        assert!(top_insert.matched.is_empty());
        assert!(top_insert.has_outside_span);
        assert!(!top_insert.has_unparsed);

        // 4. Unparsed hunk sets has_unparsed=true.
        let unparsed =
            resolve_hunk_touched_symbols_detailed(base_src, &symbols, &[OldSideHunk::Unparsed]);
        assert!(unparsed.has_unparsed);
        assert!(
            resolve_hunk_touched_symbols(base_src, &symbols, &[OldSideHunk::Unparsed]).is_none()
        );
    }
}
