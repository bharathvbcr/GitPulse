//! Store-backed bloat diagnostics: oversized symbols and god files.
//!
//! Operates purely on symbol spans, `body_nodes` counts, kinds, and export
//! flags already persisted in `payload_nodes` (schema v30) — no re-indexing or
//! schema migration is required.
//!
//! Every report carries explicit denominators (`measured_symbols`,
//! `unmeasured_symbols`, `total_files`, `unmeasured_files`) so a tree whose
//! symbols carry `NULL` `body_nodes` (regex fallback, unparsed files, or kinds
//! without body signatures) never reads as clean.

use std::collections::{BTreeMap, BTreeSet};

use devmap_extract::model::{confidence_millis, EdgeKind, Extraction, SymbolKind};
use devmap_resolve::model::ResolvedEdge;
use serde::{Deserialize, Serialize};

use crate::graph_intel::FileChurn;

/// Minimum edge confidence (in milliconfidence) for coupling signals, matching
/// `devmap_analyze::graph_intel::METRIC_FLOOR_MILLIS`.
const METRIC_FLOOR_MILLIS: i64 = 400;

/// Default AST `body_nodes` threshold for flagging an oversized symbol.
pub const DEFAULT_MIN_BODY_NODES: u32 = 150;

/// Default byte-span threshold for flagging an oversized symbol (4 KiB).
pub const DEFAULT_MIN_SYMBOL_BYTES: usize = 4_096;

/// Default total symbol count threshold for flagging a god file.
pub const DEFAULT_MIN_FILE_SYMBOLS: usize = 30;

/// Default exported symbol count threshold for flagging a god file.
pub const DEFAULT_MIN_EXPORTED_SYMBOLS: usize = 15;

/// Default cumulative `body_nodes` threshold for flagging a god file.
pub const DEFAULT_MIN_FILE_BODY_NODES: u64 = 1_500;

/// Default cumulative symbol byte-span threshold for flagging a god file (32 KiB).
pub const DEFAULT_MIN_FILE_BYTES: usize = 32_768;

/// One symbol's persisted size and export metadata.
///
/// Owned rather than borrowed so both live `Extraction` slices and SQLite
/// `payload_nodes` rows produce the exact same input shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolSizeRecord {
    pub file_path: String,
    pub symbol_name: String,
    pub qualified_name: String,
    pub kind: SymbolKind,
    pub span_start: usize,
    pub span_end: usize,
    pub is_exported: bool,
    pub body_nodes: Option<u32>,
}

impl SymbolSizeRecord {
    /// Byte length of this symbol's span.
    pub fn byte_span(&self) -> usize {
        self.span_end.saturating_sub(self.span_start)
    }
}

/// Lift symbol size records out of extractions, matching the exact fields
/// persisted in `payload_nodes` (excluding `SymbolKind::File` to prevent
/// whole-file byte double-counting).
pub fn symbol_sizes_from_extractions(extractions: &[Extraction]) -> Vec<SymbolSizeRecord> {
    let mut records = Vec::new();
    for extraction in extractions {
        for symbol in &extraction.symbols {
            if symbol.kind == SymbolKind::File {
                continue;
            }
            records.push(SymbolSizeRecord {
                file_path: extraction.file_path.clone(),
                symbol_name: symbol.name.clone(),
                qualified_name: symbol.qualified_name.clone(),
                kind: symbol.kind,
                span_start: symbol.span.start_byte,
                span_end: symbol.span.end_byte,
                is_exported: symbol.is_exported,
                body_nodes: symbol.body_signature.map(|sig| sig.nodes),
            });
        }
    }
    records
}

/// Configurable thresholds for bloat detection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BloatThresholds {
    pub min_body_nodes: u32,
    pub min_symbol_bytes: usize,
    pub min_file_symbols: usize,
    pub min_exported_symbols: usize,
    pub min_file_body_nodes: u64,
    pub min_file_bytes: usize,
}

impl Default for BloatThresholds {
    fn default() -> Self {
        Self {
            min_body_nodes: DEFAULT_MIN_BODY_NODES,
            min_symbol_bytes: DEFAULT_MIN_SYMBOL_BYTES,
            min_file_symbols: DEFAULT_MIN_FILE_SYMBOLS,
            min_exported_symbols: DEFAULT_MIN_EXPORTED_SYMBOLS,
            min_file_body_nodes: DEFAULT_MIN_FILE_BODY_NODES,
            min_file_bytes: DEFAULT_MIN_FILE_BYTES,
        }
    }
}

/// Options controlling bloat analysis filtering.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BloatOptions {
    /// Whether to include test paths (`devmap_extract::languages::is_test_path`).
    pub include_tests: bool,
}

/// A symbol flagged as oversized by `body_nodes` and/or byte span.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OversizedSymbol {
    pub file_path: String,
    pub symbol_name: String,
    pub qualified_name: String,
    pub kind: SymbolKind,
    pub span_start: usize,
    pub span_end: usize,
    pub byte_span: usize,
    pub is_exported: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_nodes: Option<u32>,
    pub bloat_score: f64,
    pub fan_in: u32,
    pub fan_out: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub churn: Option<u32>,
    pub reasons: Vec<String>,
}

/// A file flagged as a god file by symbol count, exported count, or cumulative
/// body size.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GodFile {
    pub file_path: String,
    pub symbol_count: usize,
    pub exported_symbol_count: usize,
    pub measured_symbols: usize,
    pub unmeasured_symbols: usize,
    pub total_body_nodes: u64,
    pub total_symbol_bytes: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_symbol_body_nodes: Option<u32>,
    pub max_symbol_bytes: usize,
    pub bloat_score: f64,
    pub fan_in: u32,
    pub fan_out: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub churn: Option<u32>,
    pub reasons: Vec<String>,
}

/// Full deterministic bloat analysis result with explicit measurement
/// denominators and churn provenance.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BloatSummary {
    pub oversized_symbols: Vec<OversizedSymbol>,
    pub god_files: Vec<GodFile>,
    pub total_symbols: usize,
    pub measured_symbols: usize,
    pub unmeasured_symbols: usize,
    pub total_files: usize,
    pub unmeasured_files: usize,
    pub churn_computed: bool,
    pub churn_unavailable_reason: String,
    pub churn_truncated: bool,
}

#[derive(Default)]
struct FileAccumulator {
    symbol_count: usize,
    exported_symbol_count: usize,
    measured_symbols: usize,
    unmeasured_symbols: usize,
    total_body_nodes: u64,
    total_symbol_bytes: usize,
    max_symbol_body_nodes: Option<u32>,
    max_symbol_bytes: usize,
}

fn is_metric_edge(edge: &ResolvedEdge) -> bool {
    matches!(edge.edge_kind, EdgeKind::Imports | EdgeKind::Calls)
        && confidence_millis(edge.confidence.0) >= METRIC_FLOOR_MILLIS
}

fn is_body_bearing(kind: SymbolKind) -> bool {
    matches!(kind, SymbolKind::Function | SymbolKind::Method)
}

fn file_of(node_id: &str) -> &str {
    match node_id.find("::") {
        Some(at) => &node_id[..at],
        None => node_id,
    }
}

fn round_two_decimals(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn coupling_multiplier(fan_in: u32, fan_out: u32) -> f64 {
    1.0 + 0.6 * f64::from(fan_in).ln_1p() + 0.4 * f64::from(fan_out).ln_1p()
}

fn churn_multiplier(commits: Option<u32>) -> f64 {
    match commits {
        Some(c) => 1.0 + 0.5 * f64::from(c).ln_1p(),
        None => 1.0,
    }
}

fn symbol_bloat_score(
    body_nodes: Option<u32>,
    byte_span: usize,
    thresholds: &BloatThresholds,
    fan_in: u32,
    fan_out: u32,
    churn: Option<u32>,
) -> f64 {
    let node_ratio =
        f64::from(body_nodes.unwrap_or(0)) / f64::from(thresholds.min_body_nodes.max(1));
    let byte_ratio = byte_span as f64 / (thresholds.min_symbol_bytes.max(1) as f64);
    let size_factor = node_ratio.max(byte_ratio) + 0.25 * node_ratio.min(byte_ratio);
    let raw = size_factor * coupling_multiplier(fan_in, fan_out) * churn_multiplier(churn);
    round_two_decimals(raw)
}

fn file_bloat_score(
    acc: &FileAccumulator,
    thresholds: &BloatThresholds,
    fan_in: u32,
    fan_out: u32,
    churn: Option<u32>,
) -> f64 {
    let node_ratio = acc.total_body_nodes as f64 / (thresholds.min_file_body_nodes.max(1) as f64);
    let byte_ratio = acc.total_symbol_bytes as f64 / (thresholds.min_file_bytes.max(1) as f64);
    let sym_ratio = acc.symbol_count as f64 / (thresholds.min_file_symbols.max(1) as f64);
    let exp_ratio =
        acc.exported_symbol_count as f64 / (thresholds.min_exported_symbols.max(1) as f64);
    let ast_primary = node_ratio.max(byte_ratio);
    let count_primary = 0.75 * sym_ratio.max(exp_ratio);
    let size_factor = ast_primary.max(count_primary) + 0.25 * node_ratio.min(byte_ratio);
    let raw = size_factor * coupling_multiplier(fan_in, fan_out) * churn_multiplier(churn);
    round_two_decimals(raw)
}

/// Analyze symbol size records for oversized symbols and god files using raw
/// size metrics (without coupling edges or git churn).
///
/// `unrecognized_symbols` counts persisted rows whose `kind` could not be
/// decoded; they are folded into `total_symbols` and `unmeasured_symbols` so
/// they are never silently dropped from the denominator.
pub fn analyze_bloat(
    records: &[SymbolSizeRecord],
    unrecognized_symbols: usize,
    thresholds: &BloatThresholds,
) -> BloatSummary {
    let churn = FileChurn::unavailable("git churn was not provided");
    analyze_bloat_with_context(
        records,
        unrecognized_symbols,
        thresholds,
        &[],
        &churn,
        BloatOptions::default(),
    )
}

/// Analyze symbol size records for oversized symbols and god files with
/// confidence-filtered graph coupling (`Imports`/`Calls` at or above the 0.4
/// floor), optional git churn, and test-path filtering.
///
/// Pure function of its inputs: callers load edges and [`FileChurn`] outside
/// `devmap-analyze`.
pub fn analyze_bloat_with_context(
    records: &[SymbolSizeRecord],
    unrecognized_symbols: usize,
    thresholds: &BloatThresholds,
    edges: &[ResolvedEdge],
    churn: &FileChurn,
    options: BloatOptions,
) -> BloatSummary {
    let mut symbol_pairs: BTreeSet<(&str, &str)> = BTreeSet::new();
    let mut file_pairs: BTreeSet<(&str, &str)> = BTreeSet::new();
    for edge in edges {
        if !is_metric_edge(edge) {
            continue;
        }
        let (source, target) = (edge.source_symbol.as_str(), edge.target_symbol.as_str());
        if source != target {
            symbol_pairs.insert((source, target));
        }
        let (source_file, target_file) = (file_of(source), file_of(target));
        if source_file != target_file {
            file_pairs.insert((source_file, target_file));
        }
    }

    let mut sym_fan_in: BTreeMap<&str, u32> = BTreeMap::new();
    let mut sym_fan_out: BTreeMap<&str, u32> = BTreeMap::new();
    for (source, target) in symbol_pairs {
        *sym_fan_out.entry(source).or_insert(0) += 1;
        *sym_fan_in.entry(target).or_insert(0) += 1;
    }

    let mut file_fan_in: BTreeMap<&str, u32> = BTreeMap::new();
    let mut file_fan_out: BTreeMap<&str, u32> = BTreeMap::new();
    for (source_file, target_file) in file_pairs {
        *file_fan_out.entry(source_file).or_insert(0) += 1;
        *file_fan_in.entry(target_file).or_insert(0) += 1;
    }

    let mut oversized_symbols = Vec::new();
    let mut by_file: BTreeMap<&str, FileAccumulator> = BTreeMap::new();
    let mut included_symbols = 0usize;
    let mut measured_symbols = 0usize;
    let mut unmeasured_symbols = unrecognized_symbols;

    for record in records {
        if record.kind == SymbolKind::File {
            continue;
        }
        if !options.include_tests && devmap_extract::languages::is_test_path(&record.file_path) {
            continue;
        }
        included_symbols += 1;
        let byte_span = record.byte_span();
        let callable = is_body_bearing(record.kind);
        if record.body_nodes.is_some() {
            measured_symbols += 1;
        } else if callable {
            unmeasured_symbols += 1;
        }

        let acc = by_file.entry(record.file_path.as_str()).or_default();
        acc.symbol_count += 1;
        if record.is_exported {
            acc.exported_symbol_count += 1;
        }
        if let Some(nodes) = record.body_nodes {
            acc.measured_symbols += 1;
            acc.total_body_nodes = acc.total_body_nodes.saturating_add(u64::from(nodes));
            acc.max_symbol_body_nodes = Some(
                acc.max_symbol_body_nodes
                    .map_or(nodes, |prev| prev.max(nodes)),
            );
        } else if callable {
            acc.unmeasured_symbols += 1;
        }
        acc.total_symbol_bytes = acc.total_symbol_bytes.saturating_add(byte_span);
        acc.max_symbol_bytes = acc.max_symbol_bytes.max(byte_span);

        let mut reasons = Vec::new();
        if let Some(nodes) = record.body_nodes {
            if nodes >= thresholds.min_body_nodes {
                reasons.push(format!(
                    "body_nodes {} >= {}",
                    nodes, thresholds.min_body_nodes
                ));
            }
        }
        if byte_span >= thresholds.min_symbol_bytes {
            reasons.push(format!(
                "byte_span {} >= {}",
                byte_span, thresholds.min_symbol_bytes
            ));
        }
        if !reasons.is_empty() {
            let fan_in = sym_fan_in
                .get(record.qualified_name.as_str())
                .copied()
                .unwrap_or(0);
            let fan_out = sym_fan_out
                .get(record.qualified_name.as_str())
                .copied()
                .unwrap_or(0);
            let sym_churn = if churn.computed {
                Some(
                    churn
                        .commits_by_path
                        .get(record.file_path.as_str())
                        .copied()
                        .unwrap_or(0),
                )
            } else {
                None
            };
            let bloat_score = symbol_bloat_score(
                record.body_nodes,
                byte_span,
                thresholds,
                fan_in,
                fan_out,
                sym_churn,
            );
            oversized_symbols.push(OversizedSymbol {
                file_path: record.file_path.clone(),
                symbol_name: record.symbol_name.clone(),
                qualified_name: record.qualified_name.clone(),
                kind: record.kind,
                span_start: record.span_start,
                span_end: record.span_end,
                byte_span,
                is_exported: record.is_exported,
                body_nodes: record.body_nodes,
                bloat_score,
                fan_in,
                fan_out,
                churn: sym_churn,
                reasons,
            });
        }
    }

    // Deterministic ordering: bloat_score desc, then largest body_nodes desc,
    // largest byte_span desc, then path, span_start, and qualified_name asc.
    oversized_symbols.sort_by(|left, right| {
        right
            .bloat_score
            .total_cmp(&left.bloat_score)
            .then_with(|| {
                right
                    .body_nodes
                    .unwrap_or(0)
                    .cmp(&left.body_nodes.unwrap_or(0))
            })
            .then_with(|| right.byte_span.cmp(&left.byte_span))
            .then_with(|| left.file_path.cmp(&right.file_path))
            .then_with(|| left.span_start.cmp(&right.span_start))
            .then_with(|| left.qualified_name.cmp(&right.qualified_name))
    });

    let total_files = by_file.len();
    let mut unmeasured_files = 0usize;
    let mut god_files = Vec::new();

    for (file_path, acc) in by_file {
        if acc.measured_symbols == 0 && acc.unmeasured_symbols > 0 {
            unmeasured_files += 1;
        }
        let mut reasons = Vec::new();
        if acc.symbol_count >= thresholds.min_file_symbols {
            reasons.push(format!(
                "symbol_count {} >= {}",
                acc.symbol_count, thresholds.min_file_symbols
            ));
        }
        if acc.exported_symbol_count >= thresholds.min_exported_symbols {
            reasons.push(format!(
                "exported_symbol_count {} >= {}",
                acc.exported_symbol_count, thresholds.min_exported_symbols
            ));
        }
        if acc.total_body_nodes >= thresholds.min_file_body_nodes {
            reasons.push(format!(
                "total_body_nodes {} >= {}",
                acc.total_body_nodes, thresholds.min_file_body_nodes
            ));
        }
        if acc.total_symbol_bytes >= thresholds.min_file_bytes {
            reasons.push(format!(
                "total_symbol_bytes {} >= {}",
                acc.total_symbol_bytes, thresholds.min_file_bytes
            ));
        }
        if !reasons.is_empty() {
            let fan_in = file_fan_in.get(file_path).copied().unwrap_or(0);
            let fan_out = file_fan_out.get(file_path).copied().unwrap_or(0);
            let file_churn = if churn.computed {
                Some(churn.commits_by_path.get(file_path).copied().unwrap_or(0))
            } else {
                None
            };
            let bloat_score = file_bloat_score(&acc, thresholds, fan_in, fan_out, file_churn);
            god_files.push(GodFile {
                file_path: file_path.to_string(),
                symbol_count: acc.symbol_count,
                exported_symbol_count: acc.exported_symbol_count,
                measured_symbols: acc.measured_symbols,
                unmeasured_symbols: acc.unmeasured_symbols,
                total_body_nodes: acc.total_body_nodes,
                total_symbol_bytes: acc.total_symbol_bytes,
                max_symbol_body_nodes: acc.max_symbol_body_nodes,
                max_symbol_bytes: acc.max_symbol_bytes,
                bloat_score,
                fan_in,
                fan_out,
                churn: file_churn,
                reasons,
            });
        }
    }

    // Deterministic ordering: bloat_score desc, cumulative body_nodes desc,
    // cumulative bytes desc, symbol count desc, exported count desc, file_path asc.
    god_files.sort_by(|left, right| {
        right
            .bloat_score
            .total_cmp(&left.bloat_score)
            .then_with(|| right.total_body_nodes.cmp(&left.total_body_nodes))
            .then_with(|| right.total_symbol_bytes.cmp(&left.total_symbol_bytes))
            .then_with(|| right.symbol_count.cmp(&left.symbol_count))
            .then_with(|| right.exported_symbol_count.cmp(&left.exported_symbol_count))
            .then_with(|| left.file_path.cmp(&right.file_path))
    });

    BloatSummary {
        oversized_symbols,
        god_files,
        total_symbols: included_symbols.saturating_add(unrecognized_symbols),
        measured_symbols,
        unmeasured_symbols,
        total_files,
        unmeasured_files,
        churn_computed: churn.computed,
        churn_unavailable_reason: churn.unavailable_reason.clone(),
        churn_truncated: churn.truncated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(
        file: &str,
        name: &str,
        span_start: usize,
        span_end: usize,
        is_exported: bool,
        body_nodes: Option<u32>,
    ) -> SymbolSizeRecord {
        SymbolSizeRecord {
            file_path: file.to_string(),
            symbol_name: name.to_string(),
            qualified_name: format!("{file}::{name}"),
            kind: SymbolKind::Function,
            span_start,
            span_end,
            is_exported,
            body_nodes,
        }
    }

    #[test]
    fn flags_oversized_symbols_by_body_nodes_and_byte_span() {
        let records = vec![
            record("src/small.rs", "tiny", 0, 100, false, Some(20)),
            record("src/big.rs", "by_nodes", 0, 1000, true, Some(220)),
            record("src/big.rs", "by_bytes", 1100, 6200, false, None),
            record("src/big.rs", "both", 7000, 14000, true, Some(300)),
        ];
        let summary = analyze_bloat(&records, 0, &BloatThresholds::default());
        assert_eq!(summary.total_symbols, 4);
        assert_eq!(summary.measured_symbols, 3);
        assert_eq!(summary.unmeasured_symbols, 1);
        assert_eq!(summary.oversized_symbols.len(), 3);
        // Ranked by body_nodes desc, then byte_span desc.
        assert_eq!(summary.oversized_symbols[0].symbol_name, "both");
        assert_eq!(summary.oversized_symbols[0].reasons.len(), 2);
        assert_eq!(summary.oversized_symbols[1].symbol_name, "by_nodes");
        assert_eq!(summary.oversized_symbols[1].reasons.len(), 1);
        assert_eq!(summary.oversized_symbols[2].symbol_name, "by_bytes");
        assert_eq!(summary.oversized_symbols[2].body_nodes, None);
        assert_eq!(summary.oversized_symbols[2].byte_span, 5100);
    }

    #[test]
    fn flags_god_files_and_tracks_unmeasured_denominators() {
        let mut records = Vec::new();
        // File with 16 exported symbols (triggers exported threshold = 15)
        for i in 0..16 {
            records.push(record(
                "src/exports.ts",
                &format!("fn_{i}"),
                i * 100,
                i * 100 + 80,
                true,
                Some(30),
            ));
        }
        // File with high cumulative body_nodes
        records.push(record("src/huge.py", "a", 0, 5000, false, Some(900)));
        records.push(record("src/huge.py", "b", 5000, 10000, false, Some(800)));
        // Unmeasured file (NULL body_nodes on every symbol)
        records.push(record("src/unmeasured.txt", "u1", 0, 50, false, None));

        let summary = analyze_bloat(&records, 2, &BloatThresholds::default());
        assert_eq!(summary.total_files, 3);
        assert_eq!(summary.unmeasured_files, 1);
        assert_eq!(summary.measured_symbols, 18);
        assert_eq!(summary.unmeasured_symbols, 3); // 1 NULL + 2 unrecognized
        assert_eq!(summary.total_symbols, 21);
        assert_eq!(summary.god_files.len(), 2);
        // src/huge.py has 1700 total_body_nodes > src/exports.ts's 480
        assert_eq!(summary.god_files[0].file_path, "src/huge.py");
        assert_eq!(summary.god_files[0].total_body_nodes, 1700);
        assert_eq!(summary.god_files[1].file_path, "src/exports.ts");
        assert_eq!(summary.god_files[1].exported_symbol_count, 16);
    }

    #[test]
    fn ties_are_broken_deterministically() {
        let records = vec![
            record("src/b.rs", "f", 0, 5000, false, Some(200)),
            record("src/a.rs", "f", 0, 5000, false, Some(200)),
        ];
        let summary = analyze_bloat(&records, 0, &BloatThresholds::default());
        let paths: Vec<&str> = summary
            .oversized_symbols
            .iter()
            .map(|s| s.file_path.as_str())
            .collect();
        assert_eq!(paths, vec!["src/a.rs", "src/b.rs"]);
    }

    fn edge(source: &str, target: &str, kind: EdgeKind, confidence: f32) -> ResolvedEdge {
        ResolvedEdge {
            source_file: file_of(source).to_string(),
            target_file: file_of(target).to_string(),
            source_symbol: source.to_string(),
            target_symbol: target.to_string(),
            edge_kind: kind,
            confidence: devmap_extract::model::Confidence(confidence),
            resolution: None,
            details: None,
            evidence: None,
            access_mode: None,
        }
    }

    #[test]
    fn excludes_symbol_kind_file_and_prevents_byte_double_counting() {
        let records = vec![
            SymbolSizeRecord {
                file_path: "src/app.rs".to_string(),
                symbol_name: "app.rs".to_string(),
                qualified_name: "src/app.rs".to_string(),
                kind: SymbolKind::File,
                span_start: 0,
                span_end: 40_000,
                is_exported: false,
                body_nodes: None,
            },
            record("src/app.rs", "worker", 0, 2_000, true, Some(50)),
        ];
        let summary = analyze_bloat(&records, 0, &BloatThresholds::default());
        assert_eq!(summary.total_symbols, 1);
        assert_eq!(summary.measured_symbols, 1);
        assert_eq!(summary.unmeasured_symbols, 0);
        assert!(summary.oversized_symbols.is_empty());
        assert!(summary.god_files.is_empty());
    }

    #[test]
    fn filters_test_paths_by_default_and_restores_with_include_tests() {
        let records = vec![
            record("src/prod.rs", "big_prod", 0, 6_000, true, Some(200)),
            record(
                "tests/prod_test.rs",
                "big_test",
                0,
                12_000,
                false,
                Some(400),
            ),
        ];
        let churn = FileChurn::unavailable("no git");
        let default_summary = analyze_bloat_with_context(
            &records,
            0,
            &BloatThresholds::default(),
            &[],
            &churn,
            BloatOptions::default(),
        );
        assert_eq!(default_summary.total_files, 1);
        assert_eq!(default_summary.oversized_symbols.len(), 1);
        assert_eq!(
            default_summary.oversized_symbols[0].file_path,
            "src/prod.rs"
        );

        let with_tests = analyze_bloat_with_context(
            &records,
            0,
            &BloatThresholds::default(),
            &[],
            &churn,
            BloatOptions {
                include_tests: true,
            },
        );
        assert_eq!(with_tests.total_files, 2);
        assert_eq!(with_tests.oversized_symbols.len(), 2);
        assert_eq!(
            with_tests.oversized_symbols[0].file_path,
            "tests/prod_test.rs"
        );
    }

    #[test]
    fn scopes_unmeasured_counts_to_callable_kinds_and_unrecognized() {
        let records = vec![
            SymbolSizeRecord {
                file_path: "src/types.rs".to_string(),
                symbol_name: "Config".to_string(),
                qualified_name: "src/types.rs::Config".to_string(),
                kind: SymbolKind::Struct,
                span_start: 0,
                span_end: 500,
                is_exported: true,
                body_nodes: None,
            },
            SymbolSizeRecord {
                file_path: "src/types.rs".to_string(),
                symbol_name: "MAX_RETRIES".to_string(),
                qualified_name: "src/types.rs::MAX_RETRIES".to_string(),
                kind: SymbolKind::Variable,
                span_start: 510,
                span_end: 540,
                is_exported: true,
                body_nodes: None,
            },
            SymbolSizeRecord {
                file_path: "src/unparsed.rs".to_string(),
                symbol_name: "run".to_string(),
                qualified_name: "src/unparsed.rs::run".to_string(),
                kind: SymbolKind::Method,
                span_start: 0,
                span_end: 300,
                is_exported: true,
                body_nodes: None,
            },
            record("src/ok.rs", "compute", 0, 200, true, Some(40)),
        ];
        let summary = analyze_bloat(&records, 3, &BloatThresholds::default());
        assert_eq!(summary.total_symbols, 7); // 4 records + 3 unrecognized
        assert_eq!(summary.measured_symbols, 1);
        // Only the Method with None + 3 unrecognized; Struct and Variable are excluded.
        assert_eq!(summary.unmeasured_symbols, 4);
        assert_eq!(summary.total_files, 3);
        // Only src/unparsed.rs has an unmeasured callable; src/types.rs does not.
        assert_eq!(summary.unmeasured_files, 1);
    }

    #[test]
    fn composite_score_filters_edge_confidence_deduplicates_and_outranks_static_code() {
        // Two files/symbols of identical size: hot.rs has high coupling + churn; static.rs has none.
        let records = vec![
            record("src/static.rs", "big_static", 0, 35_000, true, Some(1_600)),
            record("src/hot.rs", "big_hot", 0, 35_000, true, Some(1_600)),
        ];
        let edges = vec![
            // Valid Calls edges (>= 0.4), including a duplicate that must be deduplicated
            edge(
                "src/c1.rs::caller1",
                "src/hot.rs::big_hot",
                EdgeKind::Calls,
                0.9,
            ),
            edge(
                "src/c1.rs::caller1",
                "src/hot.rs::big_hot",
                EdgeKind::Calls,
                0.9,
            ),
            edge(
                "src/c2.rs::caller2",
                "src/hot.rs::big_hot",
                EdgeKind::Calls,
                0.4,
            ),
            edge(
                "src/hot.rs::big_hot",
                "src/dep.rs::helper",
                EdgeKind::Imports,
                0.8,
            ),
            // Below 0.4 floor -> must be ignored
            edge(
                "src/c3.rs::caller3",
                "src/static.rs::big_static",
                EdgeKind::Calls,
                0.39,
            ),
            // Non-Imports/Calls edge kind -> must be ignored
            edge(
                "src/c4.rs::caller4",
                "src/static.rs::big_static",
                EdgeKind::Contains,
                1.0,
            ),
            // Self-loop -> must be ignored
            edge(
                "src/static.rs::big_static",
                "src/static.rs::big_static",
                EdgeKind::Calls,
                1.0,
            ),
        ];

        // 1) Churn unavailable fallback: scores by size + coupling with churn_computed = false.
        let no_churn = FileChurn::unavailable("not a git repository");
        let without_churn = analyze_bloat_with_context(
            &records,
            0,
            &BloatThresholds::default(),
            &edges,
            &no_churn,
            BloatOptions::default(),
        );
        assert!(!without_churn.churn_computed);
        assert_eq!(
            without_churn.churn_unavailable_reason,
            "not a git repository"
        );
        assert_eq!(without_churn.oversized_symbols[0].symbol_name, "big_hot");
        assert_eq!(without_churn.oversized_symbols[0].fan_in, 2);
        assert_eq!(without_churn.oversized_symbols[0].fan_out, 1);
        assert_eq!(without_churn.oversized_symbols[0].churn, None);
        assert_eq!(without_churn.oversized_symbols[1].symbol_name, "big_static");
        assert_eq!(without_churn.oversized_symbols[1].fan_in, 0);
        assert_eq!(without_churn.oversized_symbols[1].fan_out, 0);
        assert!(
            without_churn.oversized_symbols[0].bloat_score
                > without_churn.oversized_symbols[1].bloat_score
        );
        assert_eq!(without_churn.god_files[0].file_path, "src/hot.rs");
        assert_eq!(without_churn.god_files[0].fan_in, 2);
        assert_eq!(without_churn.god_files[0].fan_out, 1);
        assert_eq!(without_churn.god_files[0].churn, None);
        assert!(without_churn.god_files[0].bloat_score > without_churn.god_files[1].bloat_score);

        // 2) With churn available: churn increases score further and is deterministic.
        let mut commits_by_path = BTreeMap::new();
        commits_by_path.insert("src/hot.rs".to_string(), 12);
        let with_churn_input = FileChurn {
            commits_by_path,
            computed: true,
            unavailable_reason: String::new(),
            truncated: false,
        };
        let with_churn = analyze_bloat_with_context(
            &records,
            0,
            &BloatThresholds::default(),
            &edges,
            &with_churn_input,
            BloatOptions::default(),
        );
        let with_churn_repeat = analyze_bloat_with_context(
            &records,
            0,
            &BloatThresholds::default(),
            &edges,
            &with_churn_input,
            BloatOptions::default(),
        );
        assert_eq!(with_churn, with_churn_repeat);
        assert!(with_churn.churn_computed);
        assert_eq!(with_churn.oversized_symbols[0].churn, Some(12));
        assert_eq!(with_churn.oversized_symbols[1].churn, Some(0));
        assert!(
            with_churn.oversized_symbols[0].bloat_score
                > without_churn.oversized_symbols[0].bloat_score
        );
        assert_eq!(
            with_churn.oversized_symbols[1].bloat_score,
            without_churn.oversized_symbols[1].bloat_score
        );
        // Verify 2-decimal rounding
        let score = with_churn.god_files[0].bloat_score;
        assert_eq!(score, (score * 100.0).round() / 100.0);
    }
}
