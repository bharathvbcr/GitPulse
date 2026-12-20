//! Graph-guided, token-budgeted context packing (`devmap_context_pack`).
//!
//! Combines lexical matches over symbol names, docstrings, and file bodies to
//! select high-recall seed symbols, expands a bounded k-hop ego-graph over the
//! stored CSR graph under a confidence floor, and packs full source bodies for
//! focal symbols alongside compact skeletons for graph neighbors within a
//! deterministic token budget.
//!
//! Gated behind `DEVMAP_EXP_CONTEXT_PACK=1` while under benchmark evaluation.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use devmap_store::{CsrGraphReader, GenerationEdges, StoredSymbol};
use rusqlite::{params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};

use crate::ask::{question_terms, ASK_DEFAULT_MIN_CONFIDENCE};
use crate::engine::{StoreQueryEngine, BYTES_PER_TOKEN};
use crate::model::{IndexState, RecoveryAction, ResolutionAvailability, SourceFreshness};
use crate::scope::SymbolScope;

/// Environment variable gating the experimental `devmap_context_pack` MCP tool
/// and `devmap context-pack` CLI command.
pub const EXP_CONTEXT_PACK_ENV: &str = "DEVMAP_EXP_CONTEXT_PACK";

/// Default token budget for a context pack.
pub const CONTEXT_PACK_DEFAULT_BUDGET: u32 = 4_000;

/// Default k-hop depth for ego-graph expansion.
pub const CONTEXT_PACK_DEFAULT_HOPS: u32 = 2;

/// Hard ceiling on k-hop depth so dense graphs cannot stall a turn.
pub const CONTEXT_PACK_MAX_HOPS: u32 = 3;

/// Default cap on expanded neighbor nodes.
pub const CONTEXT_PACK_DEFAULT_MAX_NODES: usize = 64;

/// Hard ceiling on expanded neighbor nodes.
pub const CONTEXT_PACK_MAX_NODES: usize = 256;

/// Default number of focal symbols to pack with full bodies.
pub const CONTEXT_PACK_DEFAULT_FOCAL_COUNT: usize = 5;

/// Hard ceiling on focal symbols.
pub const CONTEXT_PACK_MAX_FOCAL_COUNT: usize = 20;

/// Default edge confidence floor (deterministic rung = 1.0).
pub const CONTEXT_PACK_DEFAULT_MIN_CONFIDENCE: f32 = ASK_DEFAULT_MIN_CONFIDENCE;

/// Maximum bytes read per source file during lexical body seeding.
const BODY_SCAN_MAX_BYTES: u64 = 256 * 1024;

/// Maximum top body-matching files expanded into symbol seeds.
const BODY_FILE_SEED_LIMIT: usize = 12;

/// Maximum candidate files passed from the indexed lexical pre-filter into
/// exact BM25 body scoring, bounding per-launch disk reads to a tiny subset.
const BODY_FTS_PREFILTER_LIMIT: usize = 24;

/// Maximum Channel A (`ask_fts`) symbol candidates fetched per query.
const CONTEXT_PACK_FTS_LIMIT: usize = 64;

/// Repositories with at most this many indexed files can be scanned directly
/// when no body FTS5 sidecar exists yet (e.g., small repos and unit fixtures).
const SMALL_CORPUS_DIRECT_SCAN_LIMIT: usize = 128;

/// Schema version recorded in `<store>.body_fts.sqlite`.
const BODY_FTS_SCHEMA_VERSION: &str = "1";

/// Path to the `<store>.body_fts.sqlite` lexical body pre-filter sidecar
/// accompanying `store`.
pub fn body_fts_path_for_store(store: impl AsRef<Path>) -> PathBuf {
    let mut name = store.as_ref().as_os_str().to_owned();
    name.push(".body_fts.sqlite");
    PathBuf::from(name)
}

/// Summary statistics from building or incrementally refreshing `<store>.body_fts.sqlite`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BodyFtsBuildStats {
    pub indexed_files: usize,
    pub updated_files: usize,
    pub skipped_unchanged: usize,
    pub removed_files: usize,
}

/// Reciprocal Rank Fusion constant (standard k = 60).
const RRF_K: f64 = 60.0;

/// Fixed token overhead per packed focal symbol (header, path, line range).
const FOCAL_OVERHEAD_TOKENS: u32 = 18;

/// Fixed token overhead per packed neighbor skeleton.
const NEIGHBOR_OVERHEAD_TOKENS: u32 = 12;

/// Minimum remaining tokens to include a truncated focal body rather than
/// omitting the focal symbol completely.
const MIN_TRUNCATED_FOCAL_TOKENS: u32 = 40;

/// Parse a boolean feature flag value (`1`, `true`, `yes`, `on`, case-insensitive).
pub fn parse_exp_flag(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Whether `DEVMAP_EXP_CONTEXT_PACK` is enabled in the current process environment.
pub fn is_context_pack_enabled() -> bool {
    std::env::var(EXP_CONTEXT_PACK_ENV)
        .ok()
        .is_some_and(|raw| parse_exp_flag(&raw))
}

/// Caller-supplied options for [`StoreQueryEngine::context_pack_scoped`].
#[derive(Debug, Clone, PartialEq)]
pub struct ContextPackOptions {
    pub token_budget: u32,
    pub max_hops: u32,
    pub max_nodes: usize,
    pub focal_count: usize,
    pub min_confidence: f32,
}

impl Default for ContextPackOptions {
    fn default() -> Self {
        Self {
            token_budget: CONTEXT_PACK_DEFAULT_BUDGET,
            max_hops: CONTEXT_PACK_DEFAULT_HOPS,
            max_nodes: CONTEXT_PACK_DEFAULT_MAX_NODES,
            focal_count: CONTEXT_PACK_DEFAULT_FOCAL_COUNT,
            min_confidence: CONTEXT_PACK_DEFAULT_MIN_CONFIDENCE,
        }
    }
}

/// A top-ranked focal symbol packed with its full (or line-truncated) source body.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FocalSymbol {
    pub qualified_name: String,
    pub name: String,
    pub kind: String,
    pub file_path: String,
    pub line: u32,
    pub end_line: u32,
    pub score: f64,
    pub seed_sources: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    pub body: String,
    pub body_truncated: bool,
    pub tokens: u32,
}

/// A k-hop graph neighbor packed as a compact skeleton (signature + optional
/// single-line docstring) rather than a full body.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NeighborSkeleton {
    pub qualified_name: String,
    pub name: String,
    pub kind: String,
    pub file_path: String,
    pub line: u32,
    pub end_line: u32,
    pub hop: u32,
    pub relation: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub docstring: Option<String>,
    pub tokens: u32,
}

/// Explicit accounting of everything the packer truncated, dropped, or omitted.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextPackOmissions {
    pub budget_exhausted: bool,
    pub focal_omitted: u32,
    pub neighbors_truncated_by_node_cap: u32,
    pub neighbors_truncated_by_budget: u32,
    pub neighbors_omitted_by_hop_cap: u32,
    pub low_confidence_edges_dropped: u32,
    pub missing_source_files: u32,
    pub csr_used: bool,
}

/// Complete deterministic output of `devmap_context_pack` / `devmap context-pack`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContextPackReport {
    pub index_state: IndexState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovery_action: Option<RecoveryAction>,
    pub query: String,
    pub token_budget: u32,
    pub tokens_used: u32,
    pub max_hops: u32,
    pub max_nodes: usize,
    pub min_confidence: f32,
    pub seed_count: usize,
    pub focal: Vec<FocalSymbol>,
    pub neighbors: Vec<NeighborSkeleton>,
    pub omissions: ContextPackOmissions,
    pub source_freshness: SourceFreshness,
    pub resolution: ResolutionAvailability,
}

/// Lightweight deterministic suffix stemmer for English query/code tokens.
pub fn stem_token(tok: &str) -> String {
    let t = tok.to_ascii_lowercase();
    if t.len() < 5 {
        return t;
    }
    if let Some(stem) = t.strip_suffix("ies") {
        if stem.len() >= 2 {
            return format!("{stem}y");
        }
    }
    for suffix in ["ing", "ed", "es", "s"] {
        if let Some(stem) = t.strip_suffix(suffix) {
            if stem.len() >= 3 {
                return stem.to_string();
            }
        }
    }
    t
}

/// Extract query terms and their stems for lexical + body matching.
fn query_term_stems(query: &str) -> Vec<String> {
    let raw = question_terms(query);
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for term in raw {
        let lower = term.to_ascii_lowercase();
        if lower.len() < 2 {
            continue;
        }
        let stemmed = stem_token(&lower);
        if seen.insert(stemmed.clone()) {
            out.push(stemmed);
        }
    }
    out
}

/// Estimate tokens for a text payload using DevMap's canonical `BYTES_PER_TOKEN`.
fn estimate_tokens(bytes: usize, overhead: u32) -> u32 {
    let body_tokens = u32::try_from(bytes.div_ceil(BYTES_PER_TOKEN as usize)).unwrap_or(u32::MAX);
    body_tokens.saturating_add(overhead)
}

/// Convert a byte offset in `source` into a 1-based line number.
fn byte_offset_to_line(source: &str, offset: usize) -> u32 {
    let clamped = offset.min(source.len());
    let newlines = source.as_bytes()[..clamped]
        .iter()
        .filter(|&&b| b == b'\n')
        .count();
    u32::try_from(newlines + 1).unwrap_or(u32::MAX)
}

/// Slice a symbol's source body from `source`, snapping cleanly to UTF-8 char boundaries.
fn slice_symbol_body(source: &str, start: usize, end: usize) -> String {
    let mut s = start.min(source.len());
    let mut e = end.min(source.len());
    if e < s {
        e = s;
    }
    while s > 0 && !source.is_char_boundary(s) {
        s -= 1;
    }
    while e < source.len() && !source.is_char_boundary(e) {
        e += 1;
    }
    source[s..e].to_string()
}

/// Truncate `body` cleanly at a line boundary so its token estimate (plus
/// `FOCAL_OVERHEAD_TOKENS`) stays within `max_tokens`.
fn truncate_body_to_tokens(body: &str, max_tokens: u32) -> (String, bool, u32) {
    let full_cost = estimate_tokens(body.len(), FOCAL_OVERHEAD_TOKENS);
    if full_cost <= max_tokens {
        return (body.to_string(), false, full_cost);
    }
    let avail_tokens = max_tokens.saturating_sub(FOCAL_OVERHEAD_TOKENS);
    let max_bytes = (avail_tokens as usize).saturating_mul(BYTES_PER_TOKEN as usize);
    let marker = "\n// ... [truncated to fit token budget]";
    let target_bytes = max_bytes.saturating_sub(marker.len());
    let mut out = String::new();
    for line in body.lines() {
        let next_len = out.len() + line.len() + usize::from(!out.is_empty());
        if next_len > target_bytes {
            break;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(line);
    }
    if out.is_empty() && target_bytes > 0 {
        let mut cut = target_bytes.min(body.len());
        while cut > 0 && !body.is_char_boundary(cut) {
            cut -= 1;
        }
        out.push_str(&body[..cut]);
    }
    out.push_str(marker);
    let cost = estimate_tokens(out.len(), FOCAL_OVERHEAD_TOKENS).min(max_tokens);
    (out, true, cost)
}

/// Derive a compact signature from the first non-empty line of a symbol's source span.
fn first_line_signature_from_span(
    source: Option<&str>,
    start_byte: usize,
    end_byte: usize,
) -> Option<String> {
    let src = source?;
    let snippet = slice_symbol_body(src, start_byte, end_byte);
    let first_line = snippet.lines().map(str::trim).find(|l| !l.is_empty())?;
    if first_line.len() <= 160 {
        Some(first_line.to_string())
    } else {
        let mut cut = 157;
        while cut > 0 && !first_line.is_char_boundary(cut) {
            cut -= 1;
        }
        Some(format!("{}...", &first_line[..cut]))
    }
}

#[derive(Debug, Clone)]
struct SeedCandidate {
    qualified_name: String,
    name: String,
    kind: String,
    file_path: String,
    span_start: usize,
    span_end: usize,
    fts_rank: Option<usize>,
    body_rank: Option<usize>,
    score: f64,
    seed_sources: Vec<String>,
}

#[derive(Debug, Clone)]
struct ExpandedNeighbor {
    qualified_name: String,
    file_path_hint: Option<String>,
    hop: u32,
    relation: String,
}

/// Open the on-disk CSR sidecar if it matches `edges`, otherwise materialize an
/// in-memory [`CsrGraphReader`] from `edges`.
fn open_or_build_csr(
    store_path: Option<&Path>,
    edges: &GenerationEdges,
) -> anyhow::Result<CsrGraphReader> {
    if let Some(db_path) = store_path {
        let csr_path = devmap_extract::paths::csr_path_for_store(db_path);
        if csr_path.is_file() {
            if let Ok(reader) = CsrGraphReader::open_mmap(&csr_path) {
                let expected_gen = u64::from(edges.generation().unwrap_or(0));
                if reader.generation() == expected_gen
                    && reader.node_count() == edges.symbol_count()
                    && reader.ensure_unchanged().is_ok()
                {
                    return Ok(reader);
                }
            }
        }
    }
    edges.to_csr_reader()
}

/// Zero-allocation ASCII identifier splitter + suffix stemmer that counts
/// occurrences of `query_stems` in `text` and returns the total token count.
fn count_query_stems_fast(
    text: &str,
    query_stems: &[String],
    tf: &mut [f64],
    weight: f64,
) -> usize {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut total_tokens = 0usize;
    let mut buf = [0u8; 64];

    while i < len {
        // Advance to start of an ASCII alphanumeric identifier.
        while i < len && !bytes[i].is_ascii_alphanumeric() {
            i += 1;
        }
        let start = i;
        while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
            i += 1;
        }
        if start == i {
            break;
        }

        // Split snake_case / camelCase subtokens on the fly without allocating.
        let mut s = start;
        while s < i {
            while s < i && bytes[s] == b'_' {
                s += 1;
            }
            if s >= i {
                break;
            }
            let sub_start = s;
            s += 1;
            while s < i && bytes[s] != b'_' {
                let prev_lower = bytes[s - 1].is_ascii_lowercase();
                let cur_upper = bytes[s].is_ascii_uppercase();
                if prev_lower && cur_upper {
                    break;
                }
                s += 1;
            }
            let sub_len = s - sub_start;
            if sub_len < 2 {
                continue;
            }
            total_tokens += 1;
            let copy_len = sub_len.min(buf.len());
            for (dst, &src) in buf[..copy_len]
                .iter_mut()
                .zip(&bytes[sub_start..sub_start + copy_len])
            {
                *dst = src.to_ascii_lowercase();
            }
            let mut stem_len = copy_len;
            if stem_len >= 5 {
                if stem_len >= 5 && &buf[stem_len - 3..stem_len] == b"ies" {
                    buf[stem_len - 3] = b'y';
                    stem_len -= 2;
                } else if stem_len >= 6 && &buf[stem_len - 3..stem_len] == b"ing" {
                    stem_len -= 3;
                } else if stem_len >= 5
                    && (&buf[stem_len - 2..stem_len] == b"ed"
                        || &buf[stem_len - 2..stem_len] == b"es")
                {
                    stem_len -= 2;
                } else if buf[stem_len - 1] == b's' {
                    stem_len -= 1;
                }
            }
            let candidate = &buf[..stem_len];
            for (idx, q) in query_stems.iter().enumerate() {
                if q.as_bytes() == candidate {
                    tf[idx] += weight;
                    break;
                }
            }
        }
    }
    total_tokens
}

/// Slight downweight for test, benchmark, fixture, and vendor files so
/// production implementation files win ties on general natural-language queries.
fn path_role_multiplier(path: &str) -> f64 {
    let lower = path.to_ascii_lowercase();
    if lower.contains("/vendor/")
        || lower.starts_with("vendor/")
        || lower.contains("/fixtures/")
        || lower.contains("/testdata/")
        || lower.starts_with("benchmarks/")
        || lower.contains("/benchmarks/")
    {
        return 0.55;
    }
    if lower.contains("/tests/")
        || lower.starts_with("tests/")
        || lower.ends_with("_test.go")
        || lower.ends_with("_test.rs")
        || lower.ends_with(".test.ts")
        || lower.ends_with(".test.tsx")
        || lower.ends_with(".test.js")
        || lower.ends_with("_test.py")
        || lower.contains("/test_")
    {
        return 0.72;
    }
    1.0
}

/// Tokenize `text` into space-separated, lowercase, stemmed ASCII identifiers
/// using the exact same splitting/stemming rules as [`count_query_stems_fast`].
fn tokenize_stemmed_for_fts(text: &str) -> (String, usize) {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut total_tokens = 0usize;
    let mut buf = [0u8; 64];
    let mut out = String::with_capacity(text.len().min(65_536));

    while i < len {
        while i < len && !bytes[i].is_ascii_alphanumeric() {
            i += 1;
        }
        let start = i;
        while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
            i += 1;
        }
        if start == i {
            break;
        }

        let mut s = start;
        while s < i {
            while s < i && bytes[s] == b'_' {
                s += 1;
            }
            if s >= i {
                break;
            }
            let sub_start = s;
            s += 1;
            while s < i && bytes[s] != b'_' {
                let prev_lower = bytes[s - 1].is_ascii_lowercase();
                let cur_upper = bytes[s].is_ascii_uppercase();
                if prev_lower && cur_upper {
                    break;
                }
                s += 1;
            }
            let sub_len = s - sub_start;
            if sub_len < 2 {
                continue;
            }
            total_tokens += 1;
            let copy_len = sub_len.min(buf.len());
            for (dst, &src) in buf[..copy_len]
                .iter_mut()
                .zip(&bytes[sub_start..sub_start + copy_len])
            {
                *dst = src.to_ascii_lowercase();
            }
            let mut stem_len = copy_len;
            if stem_len >= 5 {
                if &buf[stem_len - 3..stem_len] == b"ies" {
                    buf[stem_len - 3] = b'y';
                    stem_len -= 2;
                } else if stem_len >= 6 && &buf[stem_len - 3..stem_len] == b"ing" {
                    stem_len -= 3;
                } else if &buf[stem_len - 2..stem_len] == b"ed"
                    || &buf[stem_len - 2..stem_len] == b"es"
                {
                    stem_len -= 2;
                } else if buf[stem_len - 1] == b's' {
                    stem_len -= 1;
                }
            }
            if let Ok(tok) = std::str::from_utf8(&buf[..stem_len]) {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(tok);
            }
        }
    }
    (out, total_tokens)
}

fn file_stat_fingerprint(source_root: Option<&Path>, rel_path: &str) -> Option<(i64, i64)> {
    let full = match source_root {
        Some(root) => root.join(rel_path),
        None => PathBuf::from(rel_path),
    };
    let meta = std::fs::metadata(full).ok()?;
    let len = i64::try_from(meta.len()).unwrap_or(i64::MAX);
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_nanos()).ok())
        .unwrap_or(0);
    Some((len, mtime_ns))
}

/// Query `<store>.body_fts.sqlite` read-only for the top candidate files matching `term_stems`.
/// Returns `(matching_paths, total_indexed_files)` when the sidecar is present and valid.
///
/// Uses per-term FTS5 doclist lookups (`SELECT rowid FROM body_fts WHERE body_fts MATCH ?1`)
/// scored by IDF in memory rather than `ORDER BY bm25(body_fts)`, which avoids touching
/// FTS5 `docsize`/content pages across thousands of OR-matched files (100x faster on large
/// repos while preserving exact BM25 re-ranking in `rank_files_by_body_bm25`).
fn query_body_fts_candidates(
    fts_path: &Path,
    term_stems: &[String],
    allowed_set: Option<&HashSet<&str>>,
    limit: usize,
) -> Option<(Vec<String>, usize)> {
    if !fts_path.is_file() || limit == 0 || term_stems.is_empty() {
        return None;
    }
    let conn = Connection::open_with_flags(
        fts_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let schema_ver: String = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'schema_version'",
            [],
            |row| row.get(0),
        )
        .ok()?;
    if schema_ver != BODY_FTS_SCHEMA_VERSION {
        return None;
    }
    let total_indexed: usize = conn
        .query_row("SELECT COUNT(*) FROM indexed_files", [], |row| {
            row.get::<_, i64>(0)
        })
        .ok()
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(0);
    if total_indexed == 0 {
        return Some((Vec::new(), 0));
    }

    let n = total_indexed as f64;
    let mut scores: HashMap<i64, f64> = HashMap::new();
    let mut stmt = conn
        .prepare("SELECT rowid FROM body_fts WHERE body_fts MATCH ?1")
        .ok()?;
    let mut path_stmt = conn
        .prepare("SELECT rowid FROM body_fts WHERE body_fts MATCH ?1")
        .ok()?;

    let mut valid_terms = 0usize;
    for stem in term_stems {
        let clean: String = stem.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
        if clean.len() < 2 {
            continue;
        }
        valid_terms += 1;

        let doc_ids: Vec<i64> = stmt
            .query_map(params![&clean], |row| row.get::<_, i64>(0))
            .ok()?
            .filter_map(Result::ok)
            .collect();
        if doc_ids.is_empty() {
            continue;
        }
        let df = doc_ids.len() as f64;
        let idf = ((n - df + 0.5) / (df + 0.5) + 1.0).ln().max(0.05);
        for rid in doc_ids {
            *scores.entry(rid).or_insert(0.0) += idf;
        }

        // Boost files whose path tokens directly match the stem.
        let path_query = format!("path_tokens : {clean}");
        if let Ok(rows) = path_stmt.query_map(params![path_query], |row| row.get::<_, i64>(0)) {
            for rid in rows.filter_map(Result::ok) {
                *scores.entry(rid).or_insert(0.0) += idf * 1.5;
            }
        }
    }

    if valid_terms == 0 {
        return None;
    }
    if scores.is_empty() {
        return Some((Vec::new(), total_indexed));
    }

    // Sort by IDF score DESC, file_id ASC for deterministic tie-breaking.
    let mut ranked: Vec<(i64, f64)> = scores.into_iter().collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    // Resolve paths in batches only for top candidates.
    let fetch_cap = if allowed_set.is_some() {
        limit.saturating_mul(4).max(limit)
    } else {
        limit
    };
    let top_ids: Vec<i64> = ranked.iter().take(fetch_cap).map(|(id, _)| *id).collect();
    let score_by_id: HashMap<i64, f64> = ranked.into_iter().take(fetch_cap).collect();

    let placeholders = std::iter::repeat_n("?", top_ids.len())
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!("SELECT file_id, path FROM indexed_files WHERE file_id IN ({placeholders})");
    let mut resolve_stmt = conn.prepare(&sql).ok()?;
    let params_ref: Vec<&dyn rusqlite::ToSql> = top_ids
        .iter()
        .map(|id| id as &dyn rusqlite::ToSql)
        .collect();
    let mut resolved: Vec<(f64, String)> = resolve_stmt
        .query_map(params_ref.as_slice(), |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })
        .ok()?
        .filter_map(Result::ok)
        .filter(|(_, path)| allowed_set.is_none_or(|set| set.contains(path.as_str())))
        .map(|(id, path)| (score_by_id.get(&id).copied().unwrap_or(0.0), path))
        .collect();

    // Deterministic final tie-break by (score DESC, path ASC).
    resolved.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let out: Vec<String> = resolved.into_iter().take(limit).map(|(_, p)| p).collect();
    Some((out, total_indexed))
}

/// Zero-disk-I/O fallback pre-filter for large repositories lacking a body FTS5 sidecar:
/// combines files surfaced by Channel A (`ask_fts`) with in-memory path-stem matches.
fn prefilter_candidates_in_memory(
    candidate_files: &[String],
    fts_seed_files: &BTreeSet<String>,
    term_stems: &[String],
    limit: usize,
) -> Vec<String> {
    if term_stems.is_empty() || candidate_files.is_empty() || limit == 0 {
        return Vec::new();
    }
    let mut scored: Vec<(f64, &str)> = Vec::new();
    let mut tf = vec![0.0_f64; term_stems.len()];
    for path in candidate_files {
        tf.fill(0.0);
        count_query_stems_fast(path, term_stems, &mut tf, 2.5);
        let mut score = tf.iter().sum::<f64>();
        if fts_seed_files.contains(path) {
            score += 5.0;
        }
        if score > 0.0 {
            score *= path_role_multiplier(path);
            scored.push((score, path.as_str()));
        }
    }
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    scored.truncate(limit);
    scored.into_iter().map(|(_, p)| p.to_string()).collect()
}

/// Deterministic BM25 body + path scorer over pre-filtered candidate files.
///
/// Returns `(file_path, bm25_score)` sorted deterministically by `(score_desc, file_path_asc)`.
fn rank_files_by_body_bm25(
    source_root: Option<&Path>,
    files: &[String],
    total_corpus_files: usize,
    term_stems: &[String],
    source_cache: &mut HashMap<String, Option<String>>,
) -> Vec<(String, f64)> {
    if term_stems.is_empty() || files.is_empty() {
        return Vec::new();
    }
    let m = term_stems.len();
    let mut doc_tf: Vec<(&str, usize, Vec<f64>)> = Vec::new();
    let mut df: Vec<usize> = vec![0; m];
    let mut total_len: usize = 0;

    for path in files {
        let content = source_cache
            .entry(path.clone())
            .or_insert_with(|| {
                devmap_extract::safe_fs::read_repo_source(source_root, path, BODY_SCAN_MAX_BYTES)
                    .ok()
            })
            .as_deref();
        let Some(body) = content else {
            continue;
        };

        let mut tf = vec![0.0_f64; m];
        // Path tokens receive a 2.5x field boost (filenames/modules are strong signals).
        count_query_stems_fast(path, term_stems, &mut tf, 2.5);
        let doc_len = count_query_stems_fast(body, term_stems, &mut tf, 1.0).max(1);
        total_len = total_len.saturating_add(doc_len);

        let mut any = false;
        for (idx, &freq) in tf.iter().enumerate() {
            if freq > 0.0 {
                df[idx] += 1;
                any = true;
            }
        }
        if any {
            doc_tf.push((path.as_str(), doc_len, tf));
        }
    }

    if doc_tf.is_empty() {
        return Vec::new();
    }

    let n = total_corpus_files.max(files.len()) as f64;
    let avgdl = (total_len as f64 / files.len().max(1) as f64).max(1.0);
    let k1 = 1.2_f64;
    let b = 0.75_f64;

    let mut scored: Vec<(String, f64)> = doc_tf
        .into_iter()
        .map(|(path, doc_len, tf)| {
            let mut score = 0.0_f64;
            for (idx, freq) in tf.into_iter().enumerate() {
                if freq <= 0.0 {
                    continue;
                }
                let doc_freq = df[idx] as f64;
                let idf = ((n - doc_freq + 0.5) / (doc_freq + 0.5) + 1.0).ln();
                let denom = freq + k1 * (1.0 - b + b * (doc_len as f64 / avgdl));
                score += idf * (freq * (k1 + 1.0) / denom);
            }
            score *= path_role_multiplier(path);
            (path.to_string(), score)
        })
        .collect();

    scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    scored.truncate(BODY_FILE_SEED_LIMIT);
    scored
}

/// Score symbols inside a body-matched file and return the best matching symbol
/// (or a file-level fallback if the file has no indexed symbols).
fn select_best_symbol_in_file(
    file_path: &str,
    source: &str,
    symbols: Option<&[StoredSymbol]>,
    term_stems: &[String],
) -> SeedCandidate {
    if let Some(syms) = symbols {
        if !syms.is_empty() {
            let m = term_stems.len();
            let mut best: Option<(&StoredSymbol, bool, usize, usize)> = None;
            let mut tf = vec![0.0_f64; m];
            for sym in syms {
                let kind_lower = sym.kind.to_ascii_lowercase();
                let is_concrete = !matches!(
                    kind_lower.as_str(),
                    "module" | "file" | "namespace" | "package"
                );
                tf.fill(0.0);
                count_query_stems_fast(&sym.name, term_stems, &mut tf, 3.0);
                count_query_stems_fast(&sym.qualified_name, term_stems, &mut tf, 3.0);
                let body = slice_symbol_body(source, sym.span_start, sym.span_end);
                count_query_stems_fast(&body, term_stems, &mut tf, 1.0);

                let distinct_cnt = tf.iter().filter(|&&v| v > 0.0).count();
                let total_hits = tf.iter().sum::<f64>().round() as usize;
                let span_len = sym.span_end.saturating_sub(sym.span_start);
                let is_better = match best {
                    None => true,
                    Some((prev_sym, prev_concrete, prev_dist, prev_hits)) => {
                        let prev_len = prev_sym.span_end.saturating_sub(prev_sym.span_start);
                        (is_concrete, distinct_cnt, total_hits)
                            > (prev_concrete, prev_dist, prev_hits)
                            || ((is_concrete, distinct_cnt, total_hits)
                                == (prev_concrete, prev_dist, prev_hits)
                                && (span_len, sym.span_start, sym.qualified_name.as_str())
                                    < (
                                        prev_len,
                                        prev_sym.span_start,
                                        prev_sym.qualified_name.as_str(),
                                    ))
                    }
                };
                if is_better {
                    best = Some((sym, is_concrete, distinct_cnt, total_hits));
                }
            }
            if let Some((sym, _, _, _)) = best {
                return SeedCandidate {
                    qualified_name: sym.qualified_name.clone(),
                    name: sym.name.clone(),
                    kind: sym.kind.clone(),
                    file_path: file_path.to_string(),
                    span_start: sym.span_start,
                    span_end: sym.span_end,
                    fts_rank: None,
                    body_rank: None,
                    score: 0.0,
                    seed_sources: Vec::new(),
                };
            }
        }
    }

    // File-level fallback when no symbol was extracted in this file.
    let end = source.len().min(4_096);
    SeedCandidate {
        qualified_name: file_path.to_string(),
        name: Path::new(file_path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(file_path)
            .to_string(),
        kind: "file".to_string(),
        file_path: file_path.to_string(),
        span_start: 0,
        span_end: end,
        fts_rank: None,
        body_rank: None,
        score: 0.0,
        seed_sources: Vec::new(),
    }
}

/// Bounded deterministic k-hop ego-graph expansion over `CsrGraphReader`
/// (outgoing callees) and `GenerationEdges` (inbound callers).
#[allow(clippy::too_many_arguments)]
fn expand_ego_graph(
    csr: &CsrGraphReader,
    edges: &GenerationEdges,
    seeds: &[SeedCandidate],
    term_stems: &[String],
    max_hops: u32,
    max_nodes: usize,
    min_confidence: f32,
    scope: Option<&crate::scope::ResolvedScope>,
    omissions: &mut ContextPackOmissions,
) -> Vec<ExpandedNeighbor> {
    if max_hops == 0 || max_nodes == 0 || seeds.is_empty() {
        return Vec::new();
    }

    let min_conf_millis = (f64::from(min_confidence) * 1000.0)
        .round()
        .clamp(0.0, 1000.0) as u16;

    let mut visited: HashSet<String> = HashSet::new();
    let mut frontier: Vec<String> = Vec::new();
    for seed in seeds {
        if visited.insert(seed.qualified_name.clone()) {
            frontier.push(seed.qualified_name.clone());
        }
    }
    frontier.sort();

    let mut expanded: Vec<ExpandedNeighbor> = Vec::new();

    for hop in 1..=max_hops {
        if frontier.is_empty() {
            break;
        }
        let mut next_candidates: BTreeMap<String, (String, Option<String>)> = BTreeMap::new();

        for sym in &frontier {
            // Outgoing edges (callees) via zero-copy CSR reader.
            if let Some(rank) = edges.symbol_rank(sym) {
                let targets = csr.outgoing_edges(rank);
                let attrs = csr.edge_attributes(rank);
                for (&target_rank, &attr) in targets.iter().zip(attrs.iter()) {
                    if attr < min_conf_millis {
                        omissions.low_confidence_edges_dropped =
                            omissions.low_confidence_edges_dropped.saturating_add(1);
                        continue;
                    }
                    let Some(target_sym) = edges.symbol_at_rank(target_rank) else {
                        continue;
                    };
                    if visited.contains(target_sym) {
                        continue;
                    }
                    next_candidates
                        .entry(target_sym.to_string())
                        .or_insert_with(|| ("callee".to_string(), None));
                }
            }

            // Inbound edges (callers) via GenerationEdges.
            for &eid in edges.into_target_symbol(sym) {
                if !edges.admits(eid, min_confidence) {
                    omissions.low_confidence_edges_dropped =
                        omissions.low_confidence_edges_dropped.saturating_add(1);
                    continue;
                }
                let src_sym = edges.source_symbol(eid);
                let src_file = edges.source_file(eid);
                if scope.is_some_and(|s| !s.contains(src_file)) {
                    continue;
                }
                if visited.contains(src_sym) {
                    continue;
                }
                next_candidates
                    .entry(src_sym.to_string())
                    .or_insert_with(|| ("caller".to_string(), Some(src_file.to_string())));
            }
        }

        let mut next_frontier = Vec::new();
        let mut ranked_candidates: Vec<(f64, String, String, Option<String>)> = next_candidates
            .into_iter()
            .map(|(neighbor_sym, (relation, file_hint))| {
                let mut tf = vec![0.0_f64; term_stems.len()];
                count_query_stems_fast(&neighbor_sym, term_stems, &mut tf, 1.0);
                let lex_score = tf.iter().sum::<f64>();
                (lex_score, neighbor_sym, relation, file_hint)
            })
            .collect();
        ranked_candidates.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

        for (_lex, neighbor_sym, relation, file_hint) in ranked_candidates {
            if expanded.len() >= max_nodes {
                omissions.neighbors_truncated_by_node_cap =
                    omissions.neighbors_truncated_by_node_cap.saturating_add(1);
                continue;
            }
            visited.insert(neighbor_sym.clone());
            next_frontier.push(neighbor_sym.clone());
            expanded.push(ExpandedNeighbor {
                qualified_name: neighbor_sym,
                file_path_hint: file_hint,
                hop,
                relation,
            });
        }
        frontier = next_frontier;
    }

    // Count unvisited admitted neighbors just beyond `max_hops` for explicit hop-cap omission metadata.
    if !frontier.is_empty() {
        let mut beyond_hop: BTreeSet<String> = BTreeSet::new();
        for sym in &frontier {
            if let Some(rank) = edges.symbol_rank(sym) {
                for (&target_rank, &attr) in csr
                    .outgoing_edges(rank)
                    .iter()
                    .zip(csr.edge_attributes(rank).iter())
                {
                    if attr >= min_conf_millis {
                        if let Some(target_sym) = edges.symbol_at_rank(target_rank) {
                            if !visited.contains(target_sym) {
                                beyond_hop.insert(target_sym.to_string());
                            }
                        }
                    }
                }
            }
            for &eid in edges.into_target_symbol(sym) {
                if edges.admits(eid, min_confidence) {
                    let src_sym = edges.source_symbol(eid);
                    if !visited.contains(src_sym) {
                        beyond_hop.insert(src_sym.to_string());
                    }
                }
            }
        }
        omissions.neighbors_omitted_by_hop_cap =
            u32::try_from(beyond_hop.len()).unwrap_or(u32::MAX);
    }

    expanded
}

impl StoreQueryEngine<'_> {
    /// Build or incrementally refresh the `<store>.body_fts.sqlite` SQLite FTS5
    /// lexical body pre-filter sidecar for this store's latest generation.
    pub fn build_body_fts_index(&self) -> anyhow::Result<BodyFtsBuildStats> {
        let Some(db_path) = self.store.path() else {
            anyhow::bail!("cannot build body FTS sidecar for an in-memory DevMap store");
        };
        let Some((_, base_root, indexed_files)) = self.store.latest_generation_files()? else {
            anyhow::bail!("no persisted generation is available in DevMap store");
        };
        let source_root = self.latest_repo_root()?.or(base_root);
        let source_root_path = source_root.as_deref().map(Path::new);
        let fts_path = body_fts_path_for_store(db_path);

        let mut conn = Connection::open(&fts_path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             CREATE TABLE IF NOT EXISTS meta (
                 key TEXT PRIMARY KEY,
                 value TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS indexed_files (
                 file_id INTEGER PRIMARY KEY AUTOINCREMENT,
                 path TEXT NOT NULL UNIQUE,
                 file_len INTEGER NOT NULL,
                 mtime_ns INTEGER NOT NULL,
                 token_count INTEGER NOT NULL
             );
             CREATE VIRTUAL TABLE IF NOT EXISTS body_fts USING fts5(
                 path_tokens,
                 body_tokens,
                 tokenize='unicode61',
                 detail=column
             );",
        )?;

        let mut existing: HashMap<String, (i64, i64, i64)> = HashMap::new();
        {
            let mut stmt =
                conn.prepare("SELECT file_id, path, file_len, mtime_ns FROM indexed_files")?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })?;
            for row in rows {
                let (file_id, path, file_len, mtime_ns) = row?;
                existing.insert(path, (file_id, file_len, mtime_ns));
            }
        }

        let mut current_paths: Vec<String> = indexed_files.into_iter().map(|(p, _)| p).collect();
        current_paths.sort();
        current_paths.dedup();
        let current_set: HashSet<&str> = current_paths.iter().map(String::as_str).collect();

        let mut stats = BodyFtsBuildStats::default();
        let tx = conn.transaction()?;

        // Remove files no longer in the latest generation.
        for (old_path, (file_id, _, _)) in &existing {
            if !current_set.contains(old_path.as_str()) {
                tx.execute("DELETE FROM body_fts WHERE rowid = ?1", params![file_id])?;
                tx.execute(
                    "DELETE FROM indexed_files WHERE file_id = ?1",
                    params![file_id],
                )?;
                stats.removed_files += 1;
            }
        }

        for path in &current_paths {
            self.cancel.check()?;
            let Some((file_len, mtime_ns)) = file_stat_fingerprint(source_root_path, path) else {
                if let Some(&(file_id, _, _)) = existing.get(path) {
                    tx.execute("DELETE FROM body_fts WHERE rowid = ?1", params![file_id])?;
                    tx.execute(
                        "DELETE FROM indexed_files WHERE file_id = ?1",
                        params![file_id],
                    )?;
                    stats.removed_files += 1;
                }
                continue;
            };
            if let Some(&(_, prev_len, prev_mtime)) = existing.get(path) {
                if prev_len == file_len && prev_mtime == mtime_ns {
                    stats.skipped_unchanged += 1;
                    stats.indexed_files += 1;
                    continue;
                }
            }

            let Ok(body) = devmap_extract::safe_fs::read_repo_source(
                source_root_path,
                path,
                BODY_SCAN_MAX_BYTES,
            ) else {
                continue;
            };
            let (path_tokens, _) = tokenize_stemmed_for_fts(path);
            let (body_tokens, token_count) = tokenize_stemmed_for_fts(&body);
            let tok_count_i64 = i64::try_from(token_count).unwrap_or(i64::MAX);

            if let Some(&(file_id, _, _)) = existing.get(path) {
                tx.execute(
                    "UPDATE indexed_files SET file_len = ?1, mtime_ns = ?2, token_count = ?3 WHERE file_id = ?4",
                    params![file_len, mtime_ns, tok_count_i64, file_id],
                )?;
                tx.execute("DELETE FROM body_fts WHERE rowid = ?1", params![file_id])?;
                tx.execute(
                    "INSERT INTO body_fts(rowid, path_tokens, body_tokens) VALUES (?1, ?2, ?3)",
                    params![file_id, path_tokens, body_tokens],
                )?;
            } else {
                tx.execute(
                    "INSERT INTO indexed_files(path, file_len, mtime_ns, token_count) VALUES (?1, ?2, ?3, ?4)",
                    params![path, file_len, mtime_ns, tok_count_i64],
                )?;
                let file_id = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO body_fts(rowid, path_tokens, body_tokens) VALUES (?1, ?2, ?3)",
                    params![file_id, path_tokens, body_tokens],
                )?;
            }
            stats.updated_files += 1;
            stats.indexed_files += 1;
        }

        tx.execute(
            "INSERT INTO meta(key, value) VALUES ('schema_version', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![BODY_FTS_SCHEMA_VERSION],
        )?;
        tx.commit()?;
        Ok(stats)
    }

    /// Build a bounded, deterministic graph-guided context pack for `query`.
    pub fn context_pack(
        &self,
        query: &str,
        opts: &ContextPackOptions,
    ) -> anyhow::Result<ContextPackReport> {
        self.context_pack_scoped(query, opts, None)
    }

    /// Build a bounded, deterministic graph-guided context pack within an
    /// optional [`SymbolScope`].
    pub fn context_pack_scoped(
        &self,
        query: &str,
        opts: &ContextPackOptions,
        scope: Option<&SymbolScope>,
    ) -> anyhow::Result<ContextPackReport> {
        self.exit(|| {
            self.cancel.check()?;
            let min_confidence = devmap_store::checked_min_confidence(opts.min_confidence)?;
            let max_hops = opts.max_hops.min(CONTEXT_PACK_MAX_HOPS);
            let max_nodes = opts.max_nodes.min(CONTEXT_PACK_MAX_NODES);
            let focal_count = opts.focal_count.clamp(1, CONTEXT_PACK_MAX_FOCAL_COUNT);
            let token_budget = opts.token_budget.min(crate::params::MAX_TOKEN_BUDGET);

            let freshness = if let Some(stacked) = self.stacked.filter(|s| s.has_delta_changes()) {
                stacked.delta_source_freshness()
            } else {
                SourceFreshness::from_store(self.store.query_source_freshness())
            };

            let Some(gen_id) = self.require_built_generation()? else {
                return Ok(ContextPackReport {
                    index_state: IndexState::Unbuilt,
                    recovery_action: Some(self.index_recovery_action()),
                    query: query.to_string(),
                    token_budget,
                    tokens_used: 0,
                    max_hops,
                    max_nodes,
                    min_confidence,
                    seed_count: 0,
                    focal: Vec::new(),
                    neighbors: Vec::new(),
                    omissions: ContextPackOmissions::default(),
                    source_freshness: freshness,
                    resolution: ResolutionAvailability::Unavailable {
                        reason: "no persisted generation is available".to_string(),
                    },
                });
            };

            let source_root = self.latest_repo_root()?;
            let source_root_path = source_root.as_deref().map(Path::new);

            let term_stems = query_term_stems(query);

            // Fast path: when unscoped and `<store>.body_fts.sqlite` exists, avoid
            // scanning all `latest_generation_files` rows (up to 40+ ms on large repos).
            let unscoped_fts_fast = if scope.is_none() && !query.trim().is_empty() {
                self.store
                    .path()
                    .map(body_fts_path_for_store)
                    .and_then(|p| {
                        query_body_fts_candidates(&p, &term_stems, None, BODY_FTS_PREFILTER_LIMIT)
                    })
                    .or_else(|| {
                        self.stacked
                            .map(|s| body_fts_path_for_store(s.lease().base_sqlite_path()))
                            .and_then(|p| {
                                query_body_fts_candidates(
                                    &p,
                                    &term_stems,
                                    None,
                                    BODY_FTS_PREFILTER_LIMIT,
                                )
                            })
                    })
            } else {
                None
            };

            let (resolved_scope, candidate_files, total_corpus_files) =
                if let Some((_, total_indexed)) = &unscoped_fts_fast {
                    (None, Vec::new(), *total_indexed)
                } else {
                    let files_opt =
                        if let Some(stacked) = self.stacked.filter(|s| s.has_delta_changes()) {
                            stacked.latest_merged_files()?
                        } else {
                            self.store.latest_generation_files()?
                        };
                    let Some((_, base_root, indexed_files)) = files_opt else {
                        return Ok(ContextPackReport {
                            index_state: IndexState::Unbuilt,
                            recovery_action: Some(self.index_recovery_action()),
                            query: query.to_string(),
                            token_budget,
                            tokens_used: 0,
                            max_hops,
                            max_nodes,
                            min_confidence,
                            seed_count: 0,
                            focal: Vec::new(),
                            neighbors: Vec::new(),
                            omissions: ContextPackOmissions::default(),
                            source_freshness: freshness,
                            resolution: ResolutionAvailability::Unavailable {
                                reason: "no persisted generation is available".to_string(),
                            },
                        });
                    };

                    let root_for_scope = source_root.as_deref().or(base_root.as_deref());
                    let resolved_scope = match scope {
                        Some(s) => Some(s.resolve(&indexed_files, root_for_scope)?),
                        None => None,
                    };
                    let mut candidate_files: Vec<String> = indexed_files
                        .iter()
                        .map(|(p, _)| p.clone())
                        .filter(|p| resolved_scope.as_ref().is_none_or(|s| s.contains(p)))
                        .collect();
                    candidate_files.sort();
                    candidate_files.dedup();
                    let count = candidate_files.len();
                    (resolved_scope, candidate_files, count)
                };
            let allowed_paths = resolved_scope.as_ref().map(|r| r.files());

            let mut omissions = ContextPackOmissions::default();
            let mut source_cache: HashMap<String, Option<String>> = HashMap::new();

            if query.trim().is_empty() {
                return Ok(ContextPackReport {
                    index_state: IndexState::Ready,
                    recovery_action: None,
                    query: query.to_string(),
                    token_budget,
                    tokens_used: 0,
                    max_hops,
                    max_nodes,
                    min_confidence,
                    seed_count: 0,
                    focal: Vec::new(),
                    neighbors: Vec::new(),
                    omissions,
                    source_freshness: freshness,
                    resolution: ResolutionAvailability::Available,
                });
            }

            // Channel A: symbol names & docstrings via ask_fts.
            let query_terms = question_terms(query);
            let probe_terms = crate::semantic::coverage_note_terms(query);
            let fts_opts = devmap_store::AskFtsOptions {
                allowed_paths,
                allowed_kinds: None,
                names_only: false,
                need_bm25_stats: false,
            };
            let fts_page = if let Some(stacked) = self.stacked.filter(|s| s.has_delta_changes()) {
                stacked.ask_fts_candidates(
                    &query_terms,
                    &probe_terms,
                    CONTEXT_PACK_FTS_LIMIT,
                    fts_opts,
                )?
            } else {
                self.store.ask_fts_candidates(
                    &query_terms,
                    &probe_terms,
                    CONTEXT_PACK_FTS_LIMIT,
                    fts_opts,
                )?
            };

            let mut seeds_by_qname: BTreeMap<String, SeedCandidate> = BTreeMap::new();
            if let Some(page) = fts_page {
                for (rank, cand) in page
                    .candidates
                    .into_iter()
                    .take(CONTEXT_PACK_FTS_LIMIT)
                    .enumerate()
                {
                    let sym = cand.symbol;
                    seeds_by_qname
                        .entry(sym.qualified_name.clone())
                        .and_modify(|existing| {
                            existing.fts_rank =
                                Some(existing.fts_rank.map_or(rank, |r| r.min(rank)));
                        })
                        .or_insert(SeedCandidate {
                            qualified_name: sym.qualified_name,
                            name: sym.name,
                            kind: sym.kind,
                            file_path: sym.path,
                            span_start: sym.span_start,
                            span_end: sym.span_end,
                            fts_rank: Some(rank),
                            body_rank: None,
                            score: 0.0,
                            seed_sources: Vec::new(),
                        });
                }
            }

            // Channel B: indexed lexical pre-filter + deterministic BM25 over
            // candidate file bodies & paths. Avoids scanning the full working tree
            // (20.8 to 67.8 MiB) on every launch.
            self.cancel.check()?;
            let allowed_set: HashSet<&str> = candidate_files.iter().map(String::as_str).collect();
            let fts_sidecar_candidates: Option<Vec<String>> =
                if let Some((hits, _)) = unscoped_fts_fast {
                    Some(hits)
                } else {
                    self.store
                        .path()
                        .map(body_fts_path_for_store)
                        .and_then(|p| {
                            query_body_fts_candidates(
                                &p,
                                &term_stems,
                                Some(&allowed_set),
                                BODY_FTS_PREFILTER_LIMIT,
                            )
                            .map(|(h, _)| h)
                        })
                        .or_else(|| {
                            self.stacked
                                .map(|s| body_fts_path_for_store(s.lease().base_sqlite_path()))
                                .and_then(|p| {
                                    query_body_fts_candidates(
                                        &p,
                                        &term_stems,
                                        Some(&allowed_set),
                                        BODY_FTS_PREFILTER_LIMIT,
                                    )
                                    .map(|(h, _)| h)
                                })
                        })
                };

            let prefiltered_files: Vec<String> = if let Some(mut hits) = fts_sidecar_candidates {
                // Include any live modified files from a stacked worktree overlay so
                // uncommitted edits in the lane are always eligible for body BM25.
                if let Some(stacked) = self.stacked.filter(|s| s.has_delta_changes()) {
                    let mut seen: HashSet<String> = hits.iter().cloned().collect();
                    let mut dirty: Vec<String> = stacked
                        .overlay()
                        .modified_files
                        .keys()
                        .filter_map(|p| p.to_str().map(str::to_string))
                        .filter(|p| resolved_scope.as_ref().is_none_or(|s| s.contains(p)))
                        .collect();
                    dirty.sort();
                    for path in dirty {
                        if seen.insert(path.clone()) {
                            hits.push(path);
                        }
                    }
                }
                hits
            } else if candidate_files.len() <= SMALL_CORPUS_DIRECT_SCAN_LIMIT {
                candidate_files.clone()
            } else {
                let fts_seed_files: BTreeSet<String> = seeds_by_qname
                    .values()
                    .map(|s| s.file_path.clone())
                    .collect();
                prefilter_candidates_in_memory(
                    &candidate_files,
                    &fts_seed_files,
                    &term_stems,
                    BODY_FTS_PREFILTER_LIMIT,
                )
            };

            let body_ranked_files = rank_files_by_body_bm25(
                source_root_path,
                &prefiltered_files,
                total_corpus_files,
                &term_stems,
                &mut source_cache,
            );

            let body_paths: Vec<&str> = body_ranked_files.iter().map(|(p, _)| p.as_str()).collect();
            let body_symbols_by_path: BTreeMap<String, Vec<StoredSymbol>> = if body_paths.is_empty()
            {
                BTreeMap::new()
            } else {
                self.store
                    .latest_symbols_for_files(&body_paths)
                    .ok()
                    .flatten()
                    .map(|page| page.rows_by_path)
                    .unwrap_or_default()
            };

            for (rank, (file_path, _bm25_score)) in body_ranked_files.into_iter().enumerate() {
                self.cancel.check()?;
                let src = source_cache
                    .get(&file_path)
                    .and_then(|o| o.as_deref())
                    .unwrap_or("");
                let syms = body_symbols_by_path.get(&file_path).map(Vec::as_slice);
                let picked = select_best_symbol_in_file(&file_path, src, syms, &term_stems);
                seeds_by_qname
                    .entry(picked.qualified_name.clone())
                    .and_modify(|existing| {
                        existing.body_rank = Some(existing.body_rank.map_or(rank, |r| r.min(rank)));
                    })
                    .or_insert_with(|| {
                        let mut c = picked;
                        c.body_rank = Some(rank);
                        c
                    });
            }

            // Fuse Channel A (name/docstring FTS) and Channel B (file-body BM25) via RRF.
            let mut fused_seeds: Vec<SeedCandidate> = seeds_by_qname
                .into_values()
                .map(|mut s| {
                    let mut score = 0.0_f64;
                    if let Some(r) = s.fts_rank {
                        score += 1.0 / (RRF_K + r as f64 + 1.0);
                        s.seed_sources.push("symbol_fts".to_string());
                    }
                    if let Some(r) = s.body_rank {
                        score += 1.5 / (RRF_K + r as f64 + 1.0);
                        s.seed_sources.push("body_bm25".to_string());
                    }
                    if s.fts_rank.is_some() && s.body_rank.is_some() {
                        score *= 1.15;
                    }
                    s.score = (score * 1_000_000.0).round() / 1_000_000.0;
                    s
                })
                .collect();

            fused_seeds.sort_by(|a, b| {
                b.score
                    .total_cmp(&a.score)
                    .then_with(|| a.file_path.cmp(&b.file_path))
                    .then_with(|| a.span_start.cmp(&b.span_start))
                    .then_with(|| a.qualified_name.cmp(&b.qualified_name))
            });

            let seed_count = fused_seeds.len();
            let focal_seeds: Vec<SeedCandidate> =
                fused_seeds.iter().take(focal_count).cloned().collect();
            let expansion_seeds: Vec<SeedCandidate> = fused_seeds
                .iter()
                .take((focal_count * 2).min(16))
                .cloned()
                .collect();

            // Bounded k-hop ego-graph expansion over the CSR graph.
            self.cancel.check()?;
            let expanded_neighbors = if let Some(edges) = self.generation_edges()? {
                let csr = open_or_build_csr(self.store.path(), &edges)?;
                omissions.csr_used = true;
                expand_ego_graph(
                    &csr,
                    &edges,
                    &expansion_seeds,
                    &term_stems,
                    max_hops,
                    max_nodes,
                    min_confidence,
                    resolved_scope.as_ref(),
                    &mut omissions,
                )
            } else {
                Vec::new()
            };

            // Pack focal symbol bodies first (up to 70% of budget when neighbors exist,
            // or 100% when no neighbors exist), then pack neighbor skeletons with all
            // remaining budget.
            let focal_budget_cap = if expanded_neighbors.is_empty() {
                token_budget
            } else {
                (u64::from(token_budget) * 70 / 100) as u32
            };

            let mut tokens_used: u32 = 0;
            let mut focal: Vec<FocalSymbol> = Vec::new();
            let mut missing_files: HashSet<String> = HashSet::new();

            let per_focal_cap = if focal_seeds.is_empty() {
                focal_budget_cap
            } else {
                (focal_budget_cap / focal_seeds.len() as u32).max(MIN_TRUNCATED_FOCAL_TOKENS)
            };

            for (idx, seed) in focal_seeds.iter().enumerate() {
                self.cancel.check()?;
                let remaining_focal = focal_budget_cap.saturating_sub(tokens_used);
                if remaining_focal < MIN_TRUNCATED_FOCAL_TOKENS {
                    omissions.focal_omitted = omissions.focal_omitted.saturating_add(1);
                    omissions.budget_exhausted = true;
                    continue;
                }
                let remaining_slots = (focal_seeds.len() - idx) as u32;
                let fair_share = (remaining_focal / remaining_slots.max(1)).max(per_focal_cap);
                let symbol_budget = fair_share.min(remaining_focal);

                let source_opt = source_cache
                    .entry(seed.file_path.clone())
                    .or_insert_with(|| {
                        devmap_extract::safe_fs::read_repo_source(
                            source_root_path,
                            &seed.file_path,
                            devmap_extract::MAX_SOURCE_BYTES,
                        )
                        .ok()
                    })
                    .clone();
                let signature = first_line_signature_from_span(
                    source_opt.as_deref(),
                    seed.span_start,
                    seed.span_end,
                );

                let (raw_body, line, end_line) = match source_opt.as_deref() {
                    Some(src) => {
                        let body = slice_symbol_body(src, seed.span_start, seed.span_end);
                        let start_line = byte_offset_to_line(src, seed.span_start);
                        let end_line = byte_offset_to_line(src, seed.span_end);
                        (body, start_line, end_line)
                    }
                    None => {
                        missing_files.insert(seed.file_path.clone());
                        (signature.clone().unwrap_or_default(), 1, 1)
                    }
                };

                let (body, body_truncated, cost) =
                    truncate_body_to_tokens(&raw_body, symbol_budget);
                if body_truncated {
                    omissions.budget_exhausted = true;
                }
                tokens_used = tokens_used.saturating_add(cost);

                focal.push(FocalSymbol {
                    qualified_name: seed.qualified_name.clone(),
                    name: seed.name.clone(),
                    kind: seed.kind.clone(),
                    file_path: seed.file_path.clone(),
                    line,
                    end_line,
                    score: seed.score,
                    seed_sources: seed.seed_sources.clone(),
                    signature,
                    body,
                    body_truncated,
                    tokens: cost,
                });
            }

            // Resolve neighbor metadata via a single indexed `payload_nodes` batch lookup
            // (avoiding per-neighbor zstd+JSON `Extraction` decompression), then pack
            // skeletons deterministically within remaining budget.
            let mut resolved_neighbors: Vec<(NeighborSkeleton, u32)> = Vec::new();
            let edges_opt = self.generation_edges()?;

            let mut neighbor_rows: Vec<(ExpandedNeighbor, String)> = Vec::new();
            for nb in expanded_neighbors {
                let file_path = nb.file_path_hint.clone().or_else(|| {
                    edges_opt.as_deref().and_then(|edges| {
                        edges
                            .from_source_symbol(&nb.qualified_name)
                            .first()
                            .map(|&eid| edges.source_file(eid).to_string())
                            .or_else(|| {
                                edges
                                    .into_target_symbol(&nb.qualified_name)
                                    .first()
                                    .map(|&eid| edges.target_file(eid).to_string())
                            })
                    })
                });
                let Some(file_path) = file_path else {
                    continue;
                };
                if resolved_scope
                    .as_ref()
                    .is_some_and(|s| !s.contains(&file_path))
                {
                    continue;
                }
                neighbor_rows.push((nb, file_path));
            }

            // Batch-lookup StoredSymbols for all neighbor short names in one indexed query.
            let short_names: Vec<&str> = neighbor_rows
                .iter()
                .map(|(nb, _)| {
                    nb.qualified_name
                        .rsplit(['.', ':', '/'])
                        .next()
                        .unwrap_or(nb.qualified_name.as_str())
                })
                .collect();
            let mut sym_by_qname: HashMap<(String, String), devmap_store::StoredSymbol> =
                HashMap::new();
            if let Ok(syms) = self
                .store
                .symbols_by_names_in_generation(gen_id, &short_names)
            {
                for sym in syms {
                    sym_by_qname
                        .entry((sym.path.clone(), sym.qualified_name.clone()))
                        .or_insert(sym);
                }
            }

            // Deterministic ordering before reading source spans so we stop hydrating
            // once the token budget is exhausted.
            neighbor_rows.sort_by(|(a, ap), (b, bp)| {
                let a_span = sym_by_qname
                    .get(&(ap.clone(), a.qualified_name.clone()))
                    .map_or(0, |s| s.span_start);
                let b_span = sym_by_qname
                    .get(&(bp.clone(), b.qualified_name.clone()))
                    .map_or(0, |s| s.span_start);
                a.hop
                    .cmp(&b.hop)
                    .then_with(|| a.relation.cmp(&b.relation))
                    .then_with(|| ap.cmp(bp))
                    .then_with(|| a_span.cmp(&b_span))
                    .then_with(|| a.qualified_name.cmp(&b.qualified_name))
            });

            for (nb, file_path) in neighbor_rows {
                self.cancel.check()?;
                if tokens_used.saturating_add(NEIGHBOR_OVERHEAD_TOKENS) > token_budget {
                    omissions.neighbors_truncated_by_budget =
                        omissions.neighbors_truncated_by_budget.saturating_add(1);
                    omissions.budget_exhausted = true;
                    continue;
                }
                let sym_opt = sym_by_qname.get(&(file_path.clone(), nb.qualified_name.clone()));
                let (name, kind, line, end_line, signature, docstring) = if let Some(sym) = sym_opt
                {
                    let source_opt = source_cache
                        .entry(file_path.clone())
                        .or_insert_with(|| {
                            devmap_extract::safe_fs::read_repo_source(
                                source_root_path,
                                &file_path,
                                devmap_extract::MAX_SOURCE_BYTES,
                            )
                            .ok()
                        })
                        .clone();
                    let (l, el, sig) = match source_opt.as_deref() {
                        Some(src) => {
                            let snippet = slice_symbol_body(src, sym.span_start, sym.span_end);
                            let first_line = snippet
                                .lines()
                                .map(str::trim)
                                .find(|line| !line.is_empty())
                                .map(|first| {
                                    if first.len() <= 160 {
                                        first.to_string()
                                    } else {
                                        let mut cut = 157;
                                        while cut > 0 && !first.is_char_boundary(cut) {
                                            cut -= 1;
                                        }
                                        format!("{}...", &first[..cut])
                                    }
                                });
                            (
                                byte_offset_to_line(src, sym.span_start),
                                byte_offset_to_line(src, sym.span_end),
                                first_line,
                            )
                        }
                        None => {
                            missing_files.insert(file_path.clone());
                            (1, 1, None)
                        }
                    };
                    (sym.name.clone(), sym.kind.clone(), l, el, sig, None)
                } else {
                    let short = nb
                        .qualified_name
                        .rsplit(['.', ':', '/'])
                        .next()
                        .unwrap_or(&nb.qualified_name)
                        .to_string();
                    (short, "symbol".to_string(), 1, 1, None, None)
                };

                let text_bytes = nb.qualified_name.len()
                    + file_path.len()
                    + signature.as_deref().map_or(0, str::len)
                    + docstring.as_deref().map_or(0, str::len);
                let cost = estimate_tokens(text_bytes, NEIGHBOR_OVERHEAD_TOKENS);

                resolved_neighbors.push((
                    NeighborSkeleton {
                        qualified_name: nb.qualified_name,
                        name,
                        kind,
                        file_path,
                        line,
                        end_line,
                        hop: nb.hop,
                        relation: nb.relation,
                        signature,
                        docstring,
                        tokens: cost,
                    },
                    cost,
                ));
            }

            // Deterministic ordering for neighbor skeletons: nearest hop first,
            // then relation (callee before caller), then file/line/qualified_name.
            resolved_neighbors.sort_by(|(a, _), (b, _)| {
                a.hop
                    .cmp(&b.hop)
                    .then_with(|| a.relation.cmp(&b.relation))
                    .then_with(|| a.file_path.cmp(&b.file_path))
                    .then_with(|| a.line.cmp(&b.line))
                    .then_with(|| a.qualified_name.cmp(&b.qualified_name))
            });

            let mut neighbors: Vec<NeighborSkeleton> = Vec::new();
            for (nb, cost) in resolved_neighbors {
                if tokens_used.saturating_add(cost) > token_budget {
                    omissions.neighbors_truncated_by_budget =
                        omissions.neighbors_truncated_by_budget.saturating_add(1);
                    omissions.budget_exhausted = true;
                    continue;
                }
                tokens_used = tokens_used.saturating_add(cost);
                neighbors.push(nb);
            }

            omissions.missing_source_files = u32::try_from(missing_files.len()).unwrap_or(u32::MAX);

            Ok(ContextPackReport {
                index_state: IndexState::Ready,
                recovery_action: None,
                query: query.to_string(),
                token_budget,
                tokens_used,
                max_hops,
                max_nodes,
                min_confidence,
                seed_count,
                focal,
                neighbors,
                omissions,
                source_freshness: freshness,
                resolution: ResolutionAvailability::Available,
            })
        })
    }
}

#[cfg(all(test, feature = "parse"))]
mod tests {
    use super::*;
    use devmap_analyze::analyze;
    use devmap_extract::extract_file;
    use devmap_extract::model::{Confidence, EdgeKind, Extraction};
    use devmap_resolve::model::ResolvedEdge;
    use devmap_store::Store;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new(prefix: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "devmap-context-pack-{prefix}-{}-{id}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn make_edge(
        src_file: &str,
        src_sym: &str,
        dst_file: &str,
        dst_sym: &str,
        confidence: f32,
    ) -> ResolvedEdge {
        ResolvedEdge {
            source_file: src_file.to_string(),
            target_file: dst_file.to_string(),
            source_symbol: src_sym.to_string(),
            target_symbol: dst_sym.to_string(),
            edge_kind: EdgeKind::Calls,
            confidence: Confidence(confidence),
            resolution: None,
            evidence: None,
            details: None,
            access_mode: None,
        }
    }

    fn build_fixture(prefix: &str) -> (TempDirGuard, Store) {
        let dir = TempDirGuard::new(prefix);
        let root = dir.path();
        std::fs::create_dir_all(root.join("src")).unwrap();

        let auth_src = "/// Validate bearer credentials.\npub fn verify_secret_token(raw: &str) -> bool {\n    // reject leaked password or api_key patterns\n    let ok = check_signature(raw);\n    audit_log(ok);\n    ok\n}\n";
        let sig_src = "/// Cryptographic signature check.\npub fn check_signature(raw: &str) -> bool {\n    !raw.is_empty()\n}\n";
        let audit_src = "/// Emit audit event.\npub fn audit_log(ok: bool) {\n    let _ = ok;\n}\n";
        let sink_src = "/// Write audit batch to disk.\npub fn flush_audit_sink() {}\n";

        std::fs::write(root.join("src/auth.rs"), auth_src).unwrap();
        std::fs::write(root.join("src/sig.rs"), sig_src).unwrap();
        std::fs::write(root.join("src/audit.rs"), audit_src).unwrap();
        std::fs::write(root.join("src/sink.rs"), sink_src).unwrap();

        let extractions = vec![
            extract_file("src/auth.rs", auth_src),
            extract_file("src/sig.rs", sig_src),
            extract_file("src/audit.rs", audit_src),
            extract_file("src/sink.rs", sink_src),
        ];

        let find_q = |ext: &Extraction, name: &str| {
            ext.symbols
                .iter()
                .find(|s| s.name == name)
                .unwrap()
                .qualified_name
                .clone()
        };
        let auth_q = find_q(&extractions[0], "verify_secret_token");
        let sig_q = find_q(&extractions[1], "check_signature");
        let audit_q = find_q(&extractions[2], "audit_log");
        let sink_q = find_q(&extractions[3], "flush_audit_sink");

        let edges = vec![
            make_edge("src/auth.rs", &auth_q, "src/sig.rs", &sig_q, 1.0),
            make_edge("src/auth.rs", &auth_q, "src/audit.rs", &audit_q, 1.0),
            make_edge("src/audit.rs", &audit_q, "src/sink.rs", &sink_q, 1.0),
            // Low-confidence edge that must be dropped under default deterministic floor.
            make_edge("src/sig.rs", &sig_q, "src/sink.rs", &sink_q, 0.4),
        ];
        let mut resolver = devmap_resolve::Resolver::new();
        resolver.index_extractions(&extractions);
        let mut resolution = resolver.resolve_all(&extractions).unwrap();
        resolution.edges = edges;
        let analysis = analyze(&extractions, &resolution);

        let db_path = root.join("devmap.sqlite");
        let store = Store::open(&db_path).unwrap();
        let opts = devmap_store::GenerationWriteOpts {
            repo_root: Some(root.to_string_lossy().into_owned()),
            ..Default::default()
        };
        store
            .save_generation_with_opts(&extractions, &resolution, &analysis, opts)
            .unwrap();
        if let Some(gen_edges) = store.generation_edges().unwrap() {
            let csr_path = devmap_extract::paths::csr_path_for_store(&db_path);
            gen_edges.to_csr_writer().write_to_file(&csr_path).unwrap();
        }
        (dir, store)
    }

    #[test]
    fn parse_exp_flag_accepts_truthy_values_only() {
        assert!(parse_exp_flag("1"));
        assert!(parse_exp_flag("true"));
        assert!(parse_exp_flag("YES"));
        assert!(parse_exp_flag(" on "));
        assert!(!parse_exp_flag("0"));
        assert!(!parse_exp_flag("false"));
        assert!(!parse_exp_flag(""));
    }

    #[test]
    fn context_pack_combines_body_seeds_and_csr_neighbors_deterministically() {
        let (_dir, store) = build_fixture("determinism");
        let engine = StoreQueryEngine::new(&store);
        let opts = ContextPackOptions {
            token_budget: 2_000,
            max_hops: 2,
            max_nodes: 16,
            focal_count: 1,
            min_confidence: 1.0,
        };
        let r1 = engine
            .context_pack("how does it reject a leaked password", &opts)
            .unwrap();
        let r2 = engine
            .context_pack("how does it reject a leaked password", &opts)
            .unwrap();
        assert_eq!(r1, r2, "context_pack must be strictly deterministic");
        assert!(r1.omissions.csr_used);
        assert_eq!(r1.focal.len(), 1);
        assert_eq!(r1.focal[0].name, "verify_secret_token");
        assert!(r1.focal[0].body.contains("reject leaked password"));
        assert!(r1.focal[0].seed_sources.contains(&"body_bm25".to_string()));
        assert!(r1.tokens_used <= opts.token_budget);

        let neighbor_names: Vec<&str> = r1.neighbors.iter().map(|n| n.name.as_str()).collect();
        assert!(neighbor_names.contains(&"check_signature"));
        assert!(neighbor_names.contains(&"audit_log"));
        assert!(neighbor_names.contains(&"flush_audit_sink"));
        assert!(
            r1.omissions.low_confidence_edges_dropped >= 1,
            "low confidence edge must be counted in omissions"
        );
    }

    #[test]
    fn context_pack_enforces_hop_node_and_budget_caps_with_omission_metadata() {
        let (_dir, store) = build_fixture("caps");
        let engine = StoreQueryEngine::new(&store);

        let hop1 = engine
            .context_pack(
                "leaked password",
                &ContextPackOptions {
                    token_budget: 2_000,
                    max_hops: 1,
                    max_nodes: 16,
                    focal_count: 1,
                    min_confidence: 1.0,
                },
            )
            .unwrap();
        assert!(hop1.neighbors.iter().all(|n| n.hop <= 1));
        assert!(hop1.omissions.neighbors_omitted_by_hop_cap >= 1);

        let node1 = engine
            .context_pack(
                "leaked password",
                &ContextPackOptions {
                    token_budget: 2_000,
                    max_hops: 2,
                    max_nodes: 1,
                    focal_count: 1,
                    min_confidence: 1.0,
                },
            )
            .unwrap();
        assert_eq!(node1.neighbors.len(), 1);
        assert!(node1.omissions.neighbors_truncated_by_node_cap >= 1);

        let tight = engine
            .context_pack(
                "leaked password",
                &ContextPackOptions {
                    token_budget: 90,
                    max_hops: 2,
                    max_nodes: 16,
                    focal_count: 1,
                    min_confidence: 1.0,
                },
            )
            .unwrap();
        assert!(tight.tokens_used <= 90);
        assert!(tight.omissions.budget_exhausted);
    }

    #[test]
    fn body_fts_sidecar_builds_incrementally_and_powers_deterministic_context_pack() {
        let (_dir, store) = build_fixture("body-fts");
        let engine = StoreQueryEngine::new(&store);

        let first = engine.build_body_fts_index().unwrap();
        assert_eq!(first.indexed_files, 4);
        assert_eq!(first.updated_files, 4);
        assert_eq!(first.skipped_unchanged, 0);
        assert_eq!(first.removed_files, 0);

        let fts_path = body_fts_path_for_store(store.path().unwrap());
        assert!(fts_path.is_file(), "body FTS sidecar must exist on disk");

        // Second build with unchanged files skips all disk reads/re-tokenization.
        let second = engine.build_body_fts_index().unwrap();
        assert_eq!(second.indexed_files, 4);
        assert_eq!(second.updated_files, 0);
        assert_eq!(second.skipped_unchanged, 4);
        assert_eq!(second.removed_files, 0);

        // Querying via the FTS5 pre-filter finds the focal body match deterministically.
        let opts = ContextPackOptions {
            token_budget: 2_000,
            max_hops: 2,
            max_nodes: 16,
            focal_count: 1,
            min_confidence: 1.0,
        };
        let r1 = engine
            .context_pack("how does it reject a leaked password", &opts)
            .unwrap();
        let r2 = engine
            .context_pack("how does it reject a leaked password", &opts)
            .unwrap();
        assert_eq!(r1, r2);
        assert_eq!(r1.focal.len(), 1);
        assert_eq!(r1.focal[0].name, "verify_secret_token");
        assert!(r1.focal[0].seed_sources.contains(&"body_bm25".to_string()));
        assert!(r1.omissions.csr_used);
    }

    #[test]
    fn in_memory_prefilter_bounds_large_corpus_without_disk_scan() {
        let files: Vec<String> = (0..300)
            .map(|i| format!("src/module_{i}/handler.rs"))
            .chain(std::iter::once(
                "src/auth/password_validator.rs".to_string(),
            ))
            .collect();
        let mut fts_seeds = BTreeSet::new();
        fts_seeds.insert("src/module_42/handler.rs".to_string());
        let stems = query_term_stems("password validator");
        let picked = prefilter_candidates_in_memory(&files, &fts_seeds, &stems, 16);
        assert!(picked.len() <= 16);
        assert!(picked.contains(&"src/auth/password_validator.rs".to_string()));
        assert!(picked.contains(&"src/module_42/handler.rs".to_string()));
    }
}

#[cfg(all(test, feature = "parse", unix))]
mod csr_sidecar_tests {
    use super::*;
    use devmap_store::{GenerationWriteOpts, Store};

    /// A version 1 sidecar beside the store (left by an earlier release) is
    /// refused, and the context pack walks a graph built from the store's
    /// edges instead: one with the hash tables, stamped for the generation.
    #[test]
    fn a_version_1_sidecar_is_refused_and_the_graph_comes_from_the_store() {
        let dir =
            std::env::temp_dir().join(format!("devmap-context-pack-csr-v1-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let tree = dir.join("tree");
        std::fs::create_dir_all(tree.join("src")).unwrap();
        std::fs::write(
            tree.join("src/a.py"),
            "def alpha():\n    return beta()\n\n\ndef beta():\n    return 1\n",
        )
        .unwrap();
        let (files, _report) = devmap_extract::extract_tree_with_report(&tree).unwrap();
        let mut resolver = devmap_resolve::Resolver::new();
        resolver.index_extractions(&files);
        let resolution = resolver.resolve_all(&files).unwrap();
        let analysis = devmap_analyze::analyze(&files, &resolution);
        let db = dir.join("devmap.sqlite");
        let store = Store::open(&db).unwrap();
        let generation = store
            .save_generation_with_metadata(
                &files,
                &resolution,
                &analysis,
                GenerationWriteOpts {
                    repo_root: Some(tree.to_string_lossy().into_owned()),
                    ..GenerationWriteOpts::default()
                },
                "cafebabe1234",
            )
            .unwrap();
        let csr = store.write_latest_csr_sidecar_strict().unwrap().unwrap();

        // The version 1 layout of the same graph.
        let mut bytes = std::fs::read(&csr).unwrap();
        let word = |b: &[u8], at: usize| u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
        let end = (word(&bytes, 64) as usize + word(&bytes, 32) as usize * 2 + 7) & !7;
        bytes[8..12].copy_from_slice(&1u32.to_le_bytes());
        bytes[12..16].copy_from_slice(&0u32.to_le_bytes());
        bytes[72..128].fill(0);
        bytes.truncate(end);
        std::fs::write(&csr, &bytes).unwrap();
        assert!(CsrGraphReader::open_mmap(&csr).is_err());

        let edges = store.generation_edges().unwrap().unwrap();
        let reader = open_or_build_csr(Some(&db), &edges).unwrap();
        assert_eq!(reader.generation(), u64::from(generation));
        assert_eq!(reader.node_count(), edges.symbol_count());
        let named = (0..reader.node_count() as u32)
            .filter(|&node| reader.node(node).is_some_and(|r| r.name_hash != 0))
            .count();
        assert!(named > 0, "fixture precondition: named nodes");
        assert_eq!(reader.name_hash_table().len(), named);
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
