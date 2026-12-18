//! Shared recovery hint builders and bounded near-match candidate ranking.
//!
//! Every candidate scanner here reuses already-loaded in-memory structures
//! (`GenerationEdges`, `latest_scope_inputs`, and `route_map`), caps output at
//! [`MAX_RECOVERY_SUGGESTIONS`] items, respects [`Cancel`], and emits metadata
//! names/paths/routes only (never file body text).

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet};

use devmap_resolve::model::ResolvedEdge;
use devmap_store::GenerationEdges;
use serde_json::Value;

use crate::cancel::{Cancel, QueryCancelled};
use crate::model::{RecoveryHint, RecoveryKind};

/// Maximum number of candidate suggestions returned in any recovery hint.
pub const MAX_RECOVERY_SUGGESTIONS: usize = 5;

/// Cap on matched files scanned in the qualified-query file-only fallback.
const MAX_QUALIFIED_FALLBACK_FILES: usize = 16;

/// Valid example Cypher query included in syntax refusal recovery hints.
pub const CYPHER_EXAMPLE_QUERY: &str =
    "MATCH (a)-[r:calls]->(b) WHERE contains(a.name, 'handler') RETURN a, b LIMIT 20";

/// Format a `(file, symbol)` pair consistently as `file::symbol` without
/// duplicating the file prefix when `symbol` is already qualified.
fn format_node_id(file: &str, symbol: &str) -> String {
    if file.is_empty()
        || symbol == file
        || symbol
            .strip_prefix(file)
            .is_some_and(|rest| rest.starts_with("::"))
    {
        symbol.to_string()
    } else {
        format!("{file}::{symbol}")
    }
}

/// Extract the bare symbol tail (after `::` or `.`) for matching against
/// queries that omit a file or type qualifier.
fn bare_symbol(name: &str) -> &str {
    let after_colons = name.rsplit("::").next().unwrap_or(name);
    after_colons.rsplit('.').next().unwrap_or(after_colons)
}

/// Reusable scratch buffers to keep per-candidate similarity scoring and
/// bounded edit distance allocation-free after initial capacity growth.
#[derive(Default)]
struct ScoreScratch {
    cand_lower: String,
    a_chars: Vec<char>,
    b_chars: Vec<char>,
    prev_row: Vec<usize>,
    curr_row: Vec<usize>,
    cand_tokens: Vec<(usize, usize)>,
}

/// Split an identifier or path into lowercase alphanumeric tokens, splitting
/// on punctuation as well as camelCase boundaries.
fn tokenize(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut prev_lower = false;

    for ch in input.chars() {
        if !ch.is_ascii_alphanumeric() {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            prev_lower = false;
            continue;
        }
        if ch.is_ascii_uppercase() && prev_lower && !current.is_empty() {
            tokens.push(std::mem::take(&mut current));
        }
        current.push(ch.to_ascii_lowercase());
        prev_lower = ch.is_ascii_lowercase();
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// Record `(start, end)` byte ranges of alphanumeric / camelCase tokens in
/// `original` into `out` without allocating per-token `String`s. Because ASCII
/// lowercasing preserves byte offsets, each range indexes directly into the
/// lowercased copy of `original`.
fn tokenize_ranges(original: &str, out: &mut Vec<(usize, usize)>) {
    out.clear();
    let mut token_start: Option<usize> = None;
    let mut prev_lower = false;

    for (idx, ch) in original.char_indices() {
        if !ch.is_ascii_alphanumeric() {
            if let Some(start) = token_start.take() {
                out.push((start, idx));
            }
            prev_lower = false;
            continue;
        }
        if ch.is_ascii_uppercase() && prev_lower {
            if let Some(start) = token_start.replace(idx) {
                out.push((start, idx));
            }
        } else if token_start.is_none() {
            token_start = Some(idx);
        }
        prev_lower = ch.is_ascii_lowercase();
    }
    if let Some(start) = token_start {
        out.push((start, original.len()));
    }
}

/// Banded Levenshtein distance over slices, reusing `prev_row` and `curr_row`.
/// Returns `None` if the true edit distance exceeds `max_dist`.
fn bounded_edit_distance_slice<T: PartialEq>(
    a: &[T],
    b: &[T],
    max_dist: usize,
    prev_row: &mut Vec<usize>,
    curr_row: &mut Vec<usize>,
) -> Option<usize> {
    let m = a.len();
    let n = b.len();
    if m.abs_diff(n) > max_dist {
        return None;
    }
    if m == 0 {
        return (n <= max_dist).then_some(n);
    }
    if n == 0 {
        return (m <= max_dist).then_some(m);
    }

    let inf = max_dist + 1;
    prev_row.clear();
    prev_row.resize(n + 1, inf);
    for (j, slot) in prev_row
        .iter_mut()
        .enumerate()
        .take((max_dist + 1).min(n + 1))
    {
        *slot = j;
    }
    curr_row.clear();
    curr_row.resize(n + 1, inf);

    for (i_idx, ai) in a.iter().enumerate() {
        let i = i_idx + 1;
        let j_start = i.saturating_sub(max_dist).max(1);
        let j_end = (i + max_dist).min(n);
        if j_start == 1 {
            curr_row[0] = i;
        } else {
            curr_row[j_start - 1] = inf;
        }
        if j_end < n {
            curr_row[j_end + 1] = inf;
        }
        let mut row_min = inf;
        for j in j_start..=j_end {
            let cost = usize::from(*ai != b[j - 1]);
            let val = (prev_row[j] + 1)
                .min(curr_row[j - 1] + 1)
                .min(prev_row[j - 1] + cost);
            curr_row[j] = val;
            if val < row_min {
                row_min = val;
            }
        }
        if row_min > max_dist {
            return None;
        }
        std::mem::swap(prev_row, curr_row);
    }
    let dist = prev_row[n];
    (dist <= max_dist).then_some(dist)
}

/// Bounded Levenshtein distance. Returns `None` if distance exceeds `max_dist`.
fn bounded_edit_distance(
    a: &str,
    b: &str,
    max_dist: usize,
    scratch: &mut ScoreScratch,
) -> Option<usize> {
    if a.is_ascii() && b.is_ascii() {
        return bounded_edit_distance_slice(
            a.as_bytes(),
            b.as_bytes(),
            max_dist,
            &mut scratch.prev_row,
            &mut scratch.curr_row,
        );
    }
    scratch.a_chars.clear();
    scratch.a_chars.extend(a.chars());
    scratch.b_chars.clear();
    scratch.b_chars.extend(b.chars());
    bounded_edit_distance_slice(
        &scratch.a_chars,
        &scratch.b_chars,
        max_dist,
        &mut scratch.prev_row,
        &mut scratch.curr_row,
    )
}

/// Compute a similarity score (0 = no match; higher is closer) between a
/// pre-lowercased query string and a candidate string without per-call heap
/// allocations.
fn similarity_score(
    query_lower: &str,
    query_tokens: &[String],
    candidate: &str,
    scratch: &mut ScoreScratch,
) -> u32 {
    if query_lower.is_empty() || candidate.is_empty() {
        return 0;
    }
    if candidate.len() == query_lower.len() && candidate.eq_ignore_ascii_case(query_lower) {
        return 1000;
    }

    scratch.cand_lower.clear();
    scratch.cand_lower.push_str(candidate);
    scratch.cand_lower.make_ascii_lowercase();

    if scratch.cand_lower == query_lower {
        return 1000;
    }

    let mut score = 0u32;

    if scratch.cand_lower.starts_with(query_lower) {
        score = 800;
    } else if scratch.cand_lower.ends_with(query_lower) {
        score = 760;
    } else if scratch.cand_lower.contains(query_lower) {
        score = 700;
    } else if query_lower.len() >= 3
        && scratch.cand_lower.len() >= 3
        && query_lower.contains(scratch.cand_lower.as_str())
    {
        score = 600;
    }

    // Bounded edit distance for typos and casing mismatches. Since exact match
    // already returned 1000, dist >= 1 yields at most 750 - 120 = 630.
    if score < 630 {
        let max_len = query_lower.len().max(scratch.cand_lower.len());
        let max_dist = (max_len / 3).clamp(1, 4);
        // Fast length-difference rejection for ASCII before entering DP.
        let can_fit = !(query_lower.is_ascii()
            && scratch.cand_lower.is_ascii()
            && query_lower.len().abs_diff(scratch.cand_lower.len()) > max_dist);
        if can_fit {
            let cand_lower = std::mem::take(&mut scratch.cand_lower);
            if let Some(dist) = bounded_edit_distance(query_lower, &cand_lower, max_dist, scratch) {
                let edit_score = 750u32.saturating_sub((dist as u32) * 120);
                score = score.max(edit_score);
            }
            scratch.cand_lower = cand_lower;
        }
    }

    // Token overlap for multi-part names, snake_case/camelCase, and paths.
    // Token overlap yields at most 500, so skip when already >= 500.
    if score < 500 && !query_tokens.is_empty() {
        tokenize_ranges(candidate, &mut scratch.cand_tokens);
        if !scratch.cand_tokens.is_empty() {
            let cand_lower = scratch.cand_lower.as_str();
            let mut matched = 0u32;
            for qt in query_tokens {
                if scratch.cand_tokens.iter().any(|&(start, end)| {
                    let ct = &cand_lower[start..end];
                    ct == qt
                        || (qt.len() >= 3 && ct.contains(qt.as_str()))
                        || (ct.len() >= 3 && qt.contains(ct))
                }) {
                    matched += 1;
                }
            }
            if matched > 0 {
                let ratio =
                    (matched * 500) / (query_tokens.len().max(scratch.cand_tokens.len()) as u32);
                score = score.max(ratio.max(100));
            }
        }
    }

    score
}

#[derive(Eq, PartialEq)]
struct RankedCandidate {
    score: u32,
    id: String,
}

impl Ord for RankedCandidate {
    fn cmp(&self, other: &Self) -> Ordering {
        // Min-heap by score (lowest score at root so it is evicted first);
        // on equal score, lexicographically largest id sits at root so
        // lexicographically smallest id wins.
        other
            .score
            .cmp(&self.score)
            .then_with(|| self.id.cmp(&other.id))
    }
}

impl PartialOrd for RankedCandidate {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Bounded top-K min-heap keeping only the highest-scoring `cap` candidates
/// (with deterministic lexicographical tie-breaking).
struct TopKCandidates {
    cap: usize,
    heap: BinaryHeap<RankedCandidate>,
}

impl TopKCandidates {
    fn new(cap: usize) -> Self {
        Self {
            cap,
            heap: BinaryHeap::with_capacity(cap + 1),
        }
    }

    fn can_accept(&self, score: u32) -> bool {
        score > 0
            && self.cap > 0
            && (self.heap.len() < self.cap || self.heap.peek().is_none_or(|w| score >= w.score))
    }

    fn insert(&mut self, score: u32, id: String) {
        if score == 0 || self.cap == 0 {
            return;
        }
        if self.heap.len() == self.cap {
            if let Some(worst) = self.heap.peek() {
                if score < worst.score || (score == worst.score && id >= worst.id) {
                    return;
                }
            }
        }
        // `cap` is tiny (5), so scanning for an existing identical id avoids
        // maintaining a separate HashSet/BTreeMap.
        if self.heap.iter().any(|entry| entry.id == id) {
            let mut items = std::mem::take(&mut self.heap).into_vec();
            for entry in &mut items {
                if entry.id == id {
                    entry.score = entry.score.max(score);
                    break;
                }
            }
            self.heap = BinaryHeap::from(items);
            return;
        }
        self.heap.push(RankedCandidate { score, id });
        if self.heap.len() > self.cap {
            self.heap.pop();
        }
    }

    fn into_sorted_vec(self) -> Vec<String> {
        let mut ranked = self.heap.into_vec();
        ranked.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.id.cmp(&b.id)));
        ranked.into_iter().map(|entry| entry.id).collect()
    }
}

struct SymbolQueryPlan<'a> {
    has_qualifier: bool,
    sym_query_lower: String,
    sym_query_tokens: Vec<String>,
    bare_query_lower: String,
    bare_tokens: Vec<String>,
    score_full_symbol: bool,
    file_query_lower: String,
    file_query_tokens: Vec<String>,
    file_query_dir: Option<&'a str>,
    file_query_base_lower: String,
    file_query_base_tokens: Vec<String>,
}

impl<'a> SymbolQueryPlan<'a> {
    fn new(trimmed: &'a str) -> Self {
        let has_qualifier =
            trimmed.contains("::") || trimmed.contains('/') || trimmed.contains('.');
        let split_colon = trimmed
            .rsplit_once("::")
            .filter(|(prefix, sym)| !prefix.is_empty() && !sym.is_empty());
        let file_qualified =
            split_colon.is_some_and(|(prefix, _)| prefix.contains('/') || prefix.contains('.'));

        let sym_query = if file_qualified {
            split_colon.map(|(_, sym)| sym).unwrap_or(trimmed)
        } else {
            trimmed
        };
        let sym_query_lower = sym_query.to_ascii_lowercase();
        let sym_query_tokens = tokenize(sym_query);
        let bare_query = bare_symbol(sym_query);
        let bare_query_lower = bare_query.to_ascii_lowercase();
        let bare_tokens = tokenize(bare_query);
        let score_full_symbol = sym_query_lower != bare_query_lower;

        let (
            file_query_lower,
            file_query_tokens,
            file_query_dir,
            file_query_base_lower,
            file_query_base_tokens,
        ) = if has_qualifier {
            let file_query = split_colon.map(|(prefix, _)| prefix).unwrap_or(trimmed);
            let file_query_base = file_query.rsplit('/').next().unwrap_or(file_query);
            (
                file_query.to_ascii_lowercase(),
                tokenize(file_query),
                file_query.rsplit_once('/').map(|(dir, _)| dir),
                file_query_base.to_ascii_lowercase(),
                tokenize(file_query_base),
            )
        } else {
            (String::new(), Vec::new(), None, String::new(), Vec::new())
        };

        Self {
            has_qualifier,
            sym_query_lower,
            sym_query_tokens,
            bare_query_lower,
            bare_tokens,
            score_full_symbol,
            file_query_lower,
            file_query_tokens,
            file_query_dir,
            file_query_base_lower,
            file_query_base_tokens,
        }
    }

    fn score_file(&self, file: &str, scratch: &mut ScoreScratch) -> u32 {
        let file_base = file.rsplit('/').next().unwrap_or(file);
        let full_score = similarity_score(
            &self.file_query_lower,
            &self.file_query_tokens,
            file,
            scratch,
        );
        let base_score = similarity_score(
            &self.file_query_base_lower,
            &self.file_query_base_tokens,
            file_base,
            scratch,
        );
        let mut fscore = full_score.max(base_score);
        if fscore > 0 {
            if let Some(qdir) = self.file_query_dir {
                if file
                    .rsplit_once('/')
                    .is_some_and(|(fdir, _)| fdir.eq_ignore_ascii_case(qdir))
                {
                    fscore = fscore.saturating_add(300);
                }
            }
        }
        fscore
    }

    fn score_symbol(&self, symbol: &str, scratch: &mut ScoreScratch) -> u32 {
        let sym_bare = bare_symbol(symbol);
        let mut base_sym_score =
            similarity_score(&self.bare_query_lower, &self.bare_tokens, sym_bare, scratch);
        if self.score_full_symbol {
            base_sym_score = base_sym_score.max(similarity_score(
                &self.sym_query_lower,
                &self.sym_query_tokens,
                symbol,
                scratch,
            ));
        }
        base_sym_score
    }
}

/// Rank up to [`MAX_RECOVERY_SUGGESTIONS`] close `file::symbol` candidates
/// from an already-loaded [`GenerationEdges`] index.
pub fn suggest_symbols_from_edges(
    index: &GenerationEdges,
    query: &str,
    cancel: &Cancel,
) -> Result<Vec<String>, QueryCancelled> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    let plan = SymbolQueryPlan::new(trimmed);
    let mut scratch = ScoreScratch::default();
    let mut top_k = TopKCandidates::new(MAX_RECOVERY_SUGGESTIONS);
    let mut step = 0usize;

    // For qualified queries (`::`, `/`, or `.`), prefilter distinct file paths
    // once across both directions before expanding any symbol edges.
    let mut matched_files: HashMap<&str, u32> = HashMap::new();
    let mut max_file_score = 0u32;
    if plan.has_qualifier {
        let mut seen_files: HashSet<&str> = HashSet::new();
        for reverse in [false, true] {
            for (file, _) in index.files(reverse) {
                if !seen_files.insert(file) {
                    continue;
                }
                step += 1;
                cancel.check_every(step)?;

                let fscore = plan.score_file(file, &mut scratch);
                if fscore > 0 {
                    max_file_score = max_file_score.max(fscore);
                    matched_files.insert(file, fscore);
                }
            }
        }
    }
    let max_file_bonus = max_file_score / 4;

    // Scan each distinct symbol in `GenerationEdges` once by dense rank.
    let mut symbol_files: HashSet<&str> = HashSet::new();
    for rank in 0..index.symbol_count() as u32 {
        step += 1;
        cancel.check_every(step)?;

        let Some(symbol) = index.symbol_at_rank(rank) else {
            continue;
        };
        let base_sym_score = plan.score_symbol(symbol, &mut scratch);

        // Never expand edge endpoints for zero-similarity symbols during the
        // symbol pass, and skip symbols that cannot beat the bounded heap even
        // with the maximum possible file bonus.
        if base_sym_score == 0 || !top_k.can_accept(base_sym_score + max_file_bonus) {
            continue;
        }

        symbol_files.clear();
        for &id in index.from_source_symbol(symbol) {
            let file = index.source_file(id);
            if !symbol_files.insert(file) {
                continue;
            }
            let file_bonus = if plan.has_qualifier {
                matched_files.get(file).copied().unwrap_or(0) / 4
            } else {
                0
            };
            let total_score = base_sym_score + file_bonus;
            if top_k.can_accept(total_score) {
                top_k.insert(total_score, format_node_id(file, symbol));
            }
        }
        for &id in index.into_target_symbol(symbol) {
            let file = index.target_file(id);
            if !symbol_files.insert(file) {
                continue;
            }
            let file_bonus = if plan.has_qualifier {
                matched_files.get(file).copied().unwrap_or(0) / 4
            } else {
                0
            };
            let total_score = base_sym_score + file_bonus;
            if top_k.can_accept(total_score) {
                top_k.insert(total_score, format_node_id(file, symbol));
            }
        }
    }

    // Qualified fallback: if the bounded heap is not yet saturated above the
    // best file match score (e.g., path-only miss or nonexistent symbol in a
    // close file), inspect only the top matched files.
    if plan.has_qualifier && top_k.can_accept(max_file_score) {
        let mut ranked_files: Vec<(u32, &str)> = matched_files
            .iter()
            .filter(|(_, &score)| top_k.can_accept(score))
            .map(|(&file, &score)| (score, file))
            .collect();
        ranked_files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
        ranked_files.truncate(MAX_QUALIFIED_FALLBACK_FILES);

        let top_file_scores: HashMap<&str, u32> = ranked_files
            .into_iter()
            .map(|(score, file)| (file, score))
            .collect();

        if !top_file_scores.is_empty() {
            let mut seen_syms: HashSet<&str> = HashSet::new();
            for reverse in [false, true] {
                for (file, ids) in index.files(reverse) {
                    let Some(&fscore) = top_file_scores.get(file) else {
                        continue;
                    };
                    if !top_k.can_accept(fscore) {
                        continue;
                    }
                    seen_syms.clear();
                    for &id in ids {
                        step += 1;
                        cancel.check_every(step)?;

                        let symbol = if reverse {
                            index.target_symbol(id)
                        } else {
                            index.source_symbol(id)
                        };
                        if !seen_syms.insert(symbol) {
                            continue;
                        }
                        if top_k.can_accept(fscore) {
                            top_k.insert(fscore, format_node_id(file, symbol));
                        }
                    }
                }
            }
        }
    }

    Ok(top_k.into_sorted_vec())
}

/// Rank up to [`MAX_RECOVERY_SUGGESTIONS`] close `file::symbol` candidates
/// from an in-memory slice of [`ResolvedEdge`]s using the exact same scoring
/// and tie-breaking as [`suggest_symbols_from_edges`].
pub fn suggest_symbols_from_resolved_edges(edges: &[ResolvedEdge], query: &str) -> Vec<String> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    let plan = SymbolQueryPlan::new(trimmed);
    let mut scratch = ScoreScratch::default();
    let mut top_k = TopKCandidates::new(MAX_RECOVERY_SUGGESTIONS);

    let mut matched_files: HashMap<&str, u32> = HashMap::new();
    let mut max_file_score = 0u32;
    if plan.has_qualifier {
        let mut seen_files: HashSet<&str> = HashSet::new();
        for edge in edges {
            for file in [edge.source_file.as_str(), edge.target_file.as_str()] {
                if !seen_files.insert(file) {
                    continue;
                }
                let fscore = plan.score_file(file, &mut scratch);
                if fscore > 0 {
                    max_file_score = max_file_score.max(fscore);
                    matched_files.insert(file, fscore);
                }
            }
        }
    }
    let max_file_bonus = max_file_score / 4;

    let mut symbol_scores: HashMap<&str, u32> = HashMap::new();
    for edge in edges {
        for (symbol, file) in [
            (edge.source_symbol.as_str(), edge.source_file.as_str()),
            (edge.target_symbol.as_str(), edge.target_file.as_str()),
        ] {
            let base_sym_score = *symbol_scores
                .entry(symbol)
                .or_insert_with(|| plan.score_symbol(symbol, &mut scratch));
            if base_sym_score == 0 || !top_k.can_accept(base_sym_score + max_file_bonus) {
                continue;
            }
            let file_bonus = if plan.has_qualifier {
                matched_files.get(file).copied().unwrap_or(0) / 4
            } else {
                0
            };
            let total_score = base_sym_score + file_bonus;
            if top_k.can_accept(total_score) {
                top_k.insert(total_score, format_node_id(file, symbol));
            }
        }
    }

    if plan.has_qualifier && top_k.can_accept(max_file_score) {
        let mut ranked_files: Vec<(u32, &str)> = matched_files
            .iter()
            .filter(|(_, &score)| top_k.can_accept(score))
            .map(|(&file, &score)| (score, file))
            .collect();
        ranked_files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
        ranked_files.truncate(MAX_QUALIFIED_FALLBACK_FILES);

        let top_file_scores: HashMap<&str, u32> = ranked_files
            .into_iter()
            .map(|(score, file)| (file, score))
            .collect();

        if !top_file_scores.is_empty() {
            for edge in edges {
                for (file, symbol) in [
                    (edge.source_file.as_str(), edge.source_symbol.as_str()),
                    (edge.target_file.as_str(), edge.target_symbol.as_str()),
                ] {
                    let Some(&fscore) = top_file_scores.get(file) else {
                        continue;
                    };
                    if top_k.can_accept(fscore) {
                        top_k.insert(fscore, format_node_id(file, symbol));
                    }
                }
            }
        }
    }

    top_k.into_sorted_vec()
}

/// Rank up to [`MAX_RECOVERY_SUGGESTIONS`] close indexed file paths.
pub fn suggest_paths(
    paths: &[String],
    query: &str,
    cancel: &Cancel,
) -> Result<Vec<String>, QueryCancelled> {
    let trimmed = query.trim();
    if trimmed.is_empty() || paths.is_empty() {
        return Ok(Vec::new());
    }
    let query_lower = trimmed.to_ascii_lowercase();
    let query_base = trimmed
        .rsplit('/')
        .next()
        .unwrap_or(trimmed)
        .to_ascii_lowercase();
    let query_tokens = tokenize(trimmed);
    let base_tokens = tokenize(&query_base);

    let mut scratch = ScoreScratch::default();
    let mut top_k = TopKCandidates::new(MAX_RECOVERY_SUGGESTIONS);
    for (idx, path) in paths.iter().enumerate() {
        cancel.check_every(idx)?;
        let path_base = path.rsplit('/').next().unwrap_or(path);
        let full_score = similarity_score(&query_lower, &query_tokens, path, &mut scratch);
        let base_score = similarity_score(&query_base, &base_tokens, path_base, &mut scratch);
        let combined = full_score.max(base_score);
        if top_k.can_accept(combined) {
            top_k.insert(combined, path.clone());
        }
    }

    Ok(top_k.into_sorted_vec())
}

/// Rank up to [`MAX_RECOVERY_SUGGESTIONS`] close route candidates from an
/// already-scanned `route_map` `"routes"` array.
pub fn suggest_routes(routes: &[Value], target: &str) -> Vec<String> {
    let trimmed = target.trim();
    if trimmed.is_empty() || routes.is_empty() {
        return Vec::new();
    }
    let query_lower = trimmed.to_ascii_lowercase();
    let query_tokens = tokenize(trimmed);
    // Strip optional leading HTTP verb from target for path-only comparison.
    let target_path = trimmed
        .split_once(' ')
        .map(|(_, rest)| rest.trim())
        .unwrap_or(trimmed)
        .to_ascii_lowercase();
    let path_tokens = tokenize(&target_path);

    let mut scratch = ScoreScratch::default();
    let mut top_k = TopKCandidates::new(MAX_RECOVERY_SUGGESTIONS);
    for route in routes {
        let id = route["id"].as_str().unwrap_or("");
        let path = route["path"].as_str().unwrap_or("");
        let label = if !id.is_empty() { id } else { path };
        if label.is_empty() {
            continue;
        }
        let id_score = similarity_score(&query_lower, &query_tokens, id, &mut scratch);
        let path_score = similarity_score(&target_path, &path_tokens, path, &mut scratch);
        let combined = id_score.max(path_score);
        if top_k.can_accept(combined) {
            top_k.insert(combined, label.to_string());
        }
    }

    top_k.into_sorted_vec()
}

/// Plain-language miss message and recovery hint for `symbol_dependencies`,
/// `impact`, and `trace` when a symbol is not in a built index.
pub fn symbol_miss_hint(
    target: &str,
    suggestions: Vec<String>,
    call_blind_suffix: Option<&str>,
) -> (String, RecoveryHint) {
    let base = if suggestions.is_empty() {
        format!(
            "'{target}' is not indexed in this repository. Use devmap_search to find the exact symbol name or file::symbol."
        )
    } else {
        format!(
            "'{target}' is not indexed in this repository. Closest indexed matches: {}. Use devmap_search to locate the exact symbol.",
            suggestions.join(", ")
        )
    };
    let reason = match call_blind_suffix {
        Some(blind) => format!("{base} ({blind})"),
        None => base.clone(),
    };
    let hint = RecoveryHint {
        kind: RecoveryKind::SymbolNotFound,
        message: base,
        suggestions,
        next_tool: Some("devmap_search".to_string()),
    };
    (reason, hint)
}

/// Plain-language miss message and recovery hint for `trace_between` when one
/// or both endpoints are absent from the built index.
pub fn endpoint_miss_hint(
    missing_from: Option<&str>,
    missing_to: Option<&str>,
    suggestions: Vec<String>,
) -> (String, RecoveryHint) {
    let subject = match (missing_from, missing_to) {
        (Some(f), Some(t)) => {
            format!("neither 'from' endpoint '{f}' nor 'to' endpoint '{t}' was found in the index")
        }
        (Some(f), None) => format!("'from' endpoint '{f}' was not found in the index"),
        (None, Some(t)) => format!("'to' endpoint '{t}' was not found in the index"),
        (None, None) => "trace endpoint was not found in the index".to_string(),
    };
    let message = if suggestions.is_empty() {
        format!(
            "{subject}. Use devmap_search to find the exact indexed symbol name or file::symbol."
        )
    } else {
        format!(
            "{subject}. Closest indexed matches: {}. Use devmap_search to confirm the exact symbol.",
            suggestions.join(", ")
        )
    };
    let hint = RecoveryHint {
        kind: RecoveryKind::EndpointNotFound,
        message: message.clone(),
        suggestions,
        next_tool: Some("devmap_search".to_string()),
    };
    (message, hint)
}

/// Recovery hint for `trace_between` depth/node budget exhaustion.
pub fn path_exhausted_hint(
    from: &str,
    to: &str,
    limits: &str,
    visited: usize,
) -> (String, RecoveryHint) {
    let reason = format!(
        "search from {from:?} to {to:?} stopped at {limits} after visiting \
         {visited} nodes without reaching the target; whether a path exists \
         is unknown — retry with a larger depth"
    );
    let hint = RecoveryHint {
        kind: RecoveryKind::PathExhausted,
        message: format!(
            "Traversal stopped at {limits} after visiting {visited} nodes. Increase depth to search deeper."
        ),
        suggestions: Vec::new(),
        next_tool: Some("devmap_trace".to_string()),
    };
    (reason, hint)
}

/// Recovery hint for `skeleton` when a path is absent from a built index.
pub fn file_not_in_index_hint(path: &str, suggestions: Vec<String>) -> RecoveryHint {
    let message = if suggestions.is_empty() {
        format!(
            "'{path}' is not in the index. Use devmap_search to locate indexed files or symbols."
        )
    } else {
        format!(
            "'{path}' is not in the index. Closest indexed files: {}. Use devmap_search to confirm the repository-relative path.",
            suggestions.join(", ")
        )
    };
    RecoveryHint {
        kind: RecoveryKind::FileNotInIndex,
        message,
        suggestions,
        next_tool: Some("devmap_search".to_string()),
    }
}

/// Recovery hint for `literals` when zero sites match on a built index.
pub fn literals_empty_hint(query: &str, exact: bool) -> RecoveryHint {
    let message = if exact {
        format!(
            "No indexed string literal exactly equaled '{query}'. Retry with exact=false for prefix/substring matching, or use devmap_search if '{query}' is a symbol name."
        )
    } else {
        format!(
            "No indexed string literal matched '{query}'. Check spelling or casing, or use devmap_search if '{query}' is a symbol name."
        )
    };
    RecoveryHint {
        kind: RecoveryKind::NoLiteralMatches,
        message,
        suggestions: Vec::new(),
        next_tool: Some("devmap_search".to_string()),
    }
}

/// Recovery hint for zero-result keyword `search`.
pub fn search_empty_hint(query: &str) -> RecoveryHint {
    let message = format!(
        "No symbol matched '{query}'. Search matches symbol names, qualified names, and file paths (not file bodies). Try devmap_ask for plain-language queries or devmap_literals for string constants."
    );
    RecoveryHint {
        kind: RecoveryKind::NoSearchMatches,
        message,
        suggestions: Vec::new(),
        next_tool: Some("devmap_ask".to_string()),
    }
}

/// Recovery hint for zero-result `semantic` search.
pub fn semantic_empty_hint(query: &str) -> RecoveryHint {
    let message = format!(
        "No symbol name scored against '{query}'. Semantic search matches symbol names and qualified names (not file bodies). Try devmap_search with a shorter substring or devmap_literals for string constants."
    );
    RecoveryHint {
        kind: RecoveryKind::NoSearchMatches,
        message,
        suggestions: Vec::new(),
        next_tool: Some("devmap_search".to_string()),
    }
}

/// Recovery hint for zero-result `ask`.
pub fn ask_empty_hint(query: &str) -> RecoveryHint {
    let message = format!(
        "No symbol name or docstring matched '{query}'. Ask seeds on names and docstrings (not file bodies). Try devmap_search with a narrower identifier or devmap_literals for string constants."
    );
    RecoveryHint {
        kind: RecoveryKind::NoSearchMatches,
        message,
        suggestions: Vec::new(),
        next_tool: Some("devmap_search".to_string()),
    }
}

/// Recovery hint for `api_impact` when no route matches the requested target.
pub fn route_not_found_hint(target: &str, suggestions: Vec<String>) -> RecoveryHint {
    let message = if suggestions.is_empty() {
        format!("No route matched '{target}'. Use devmap_routes to list all discovered routes.")
    } else {
        format!(
            "No route matched '{target}'. Closest discovered routes: {}. Use devmap_routes to list all routes.",
            suggestions.join(", ")
        )
    };
    RecoveryHint {
        kind: RecoveryKind::RouteNotFound,
        message,
        suggestions,
        next_tool: Some("devmap_routes".to_string()),
    }
}

/// Recovery hint for `cypher` syntax/clause refusals.
pub fn cypher_syntax_hint(message: impl Into<String>) -> RecoveryHint {
    RecoveryHint {
        kind: RecoveryKind::CypherSyntaxError,
        message: message.into(),
        suggestions: vec![CYPHER_EXAMPLE_QUERY.to_string()],
        next_tool: Some("devmap_cypher".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn suggest_paths_ranks_closest_and_caps_at_five() {
        let paths: Vec<String> = (0..12)
            .map(|i| format!("src/handlers_{i}.rs"))
            .chain(std::iter::once("src/handler.rs".to_string()))
            .collect();
        let cancel = Cancel::new();
        let suggestions = suggest_paths(&paths, "src/handlr.rs", &cancel).unwrap();
        assert_eq!(suggestions.len(), MAX_RECOVERY_SUGGESTIONS);
        assert_eq!(suggestions[0], "src/handler.rs");
    }

    #[test]
    fn suggest_paths_respects_cancellation() {
        let paths: Vec<String> = (0..200).map(|i| format!("src/file_{i}.rs")).collect();
        let cancel = Cancel::new();
        cancel.cancel();
        assert!(suggest_paths(&paths, "file", &cancel).is_err());
    }

    #[test]
    fn suggest_routes_ranks_closest_routes_and_caps_at_five() {
        let routes: Vec<Value> = vec![
            json!({"id": "GET /api/users", "path": "/api/users"}),
            json!({"id": "POST /api/users", "path": "/api/users"}),
            json!({"id": "GET /api/users/:id", "path": "/api/users/:id"}),
            json!({"id": "DELETE /api/users/:id", "path": "/api/users/:id"}),
            json!({"id": "PATCH /api/users/:id", "path": "/api/users/:id"}),
            json!({"id": "GET /api/users/:id/roles", "path": "/api/users/:id/roles"}),
            json!({"id": "GET /health", "path": "/health"}),
        ];
        let suggestions = suggest_routes(&routes, "/api/usrs");
        assert_eq!(suggestions.len(), MAX_RECOVERY_SUGGESTIONS);
        assert!(suggestions.iter().any(|s| s.contains("/api/users")));
    }

    #[test]
    fn recovery_hint_omits_empty_optional_fields() {
        let hint = literals_empty_hint("foo", false);
        let value = serde_json::to_value(&hint).unwrap();
        assert_eq!(value["kind"], json!("no_literal_matches"));
        assert!(value.get("suggestions").is_none());
        assert_eq!(value["next_tool"], json!("devmap_search"));
    }

    fn reference_levenshtein(a: &str, b: &str) -> usize {
        let a_chars: Vec<char> = a.chars().collect();
        let b_chars: Vec<char> = b.chars().collect();
        let m = a_chars.len();
        let n = b_chars.len();
        let mut prev: Vec<usize> = (0..=n).collect();
        let mut curr = vec![0; n + 1];
        for i in 1..=m {
            curr[0] = i;
            for j in 1..=n {
                let cost = usize::from(a_chars[i - 1] != b_chars[j - 1]);
                curr[j] = (prev[j] + 1).min(curr[j - 1] + 1).min(prev[j - 1] + cost);
            }
            std::mem::swap(&mut prev, &mut curr);
        }
        prev[n]
    }

    #[test]
    fn bounded_edit_distance_matches_reference_across_ascii_and_unicode() {
        let pairs = [
            ("", ""),
            ("", "abc"),
            ("abc", ""),
            ("kitten", "sitting"),
            ("handle_requst", "handle_request"),
            ("commanderror", "command_error"),
            ("ipc_error", "error"),
            ("abcdef", "azced"),
            ("café", "cafe"),
            ("naïve", "naive"),
            ("αβγδ", "αβδγ"),
            ("short", "much_longer_string"),
        ];
        let mut scratch = ScoreScratch::default();
        for (a, b) in pairs {
            let exact = reference_levenshtein(a, b);
            for max_dist in 0..=4 {
                let expected = (exact <= max_dist).then_some(exact);
                let actual = bounded_edit_distance(a, b, max_dist, &mut scratch);
                assert_eq!(
                    actual, expected,
                    "pair=({a:?}, {b:?}) max_dist={max_dist} exact={exact}"
                );
            }
        }
    }

    #[test]
    fn similarity_score_matches_camel_case_and_typos_without_allocating_results() {
        let mut scratch = ScoreScratch::default();
        let tokens = tokenize("commandError");
        let exact = similarity_score("commanderror", &tokens, "CommandError", &mut scratch);
        let camel_overlap =
            similarity_score("commanderror", &tokens, "parseCommandPayload", &mut scratch);
        let typo_tokens = tokenize("handle_requst");
        let typo = similarity_score(
            "handle_requst",
            &typo_tokens,
            "handle_request",
            &mut scratch,
        );
        let unrelated = similarity_score("handle_requst", &typo_tokens, "zzzz_other", &mut scratch);

        assert_eq!(exact, 1000);
        assert!(camel_overlap > 0, "expected camelCase token match");
        assert!(typo >= 600, "expected high typo score, got {typo}");
        assert_eq!(unrelated, 0);
    }

    #[test]
    fn top_k_candidates_keeps_best_scores_dedups_and_breaks_ties_lexicographically() {
        let mut top = TopKCandidates::new(3);
        top.insert(500, "b.rs::sym".to_string());
        top.insert(500, "a.rs::sym".to_string());
        top.insert(500, "c.rs::sym".to_string());
        top.insert(500, "d.rs::sym".to_string());
        // Duplicate with higher score should upgrade the existing entry.
        top.insert(900, "c.rs::sym".to_string());
        top.insert(700, "z.rs::sym".to_string());

        let ranked = top.into_sorted_vec();
        assert_eq!(
            ranked,
            vec![
                "c.rs::sym".to_string(),
                "z.rs::sym".to_string(),
                "a.rs::sym".to_string(),
            ]
        );
    }
}
