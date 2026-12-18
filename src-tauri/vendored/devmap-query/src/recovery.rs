//! Shared recovery hint builders and bounded near-match candidate ranking.
//!
//! Every candidate scanner here reuses already-loaded in-memory structures
//! (`GenerationEdges`, `latest_scope_inputs`, and `route_map`), caps output at
//! [`MAX_RECOVERY_SUGGESTIONS`] items, respects [`Cancel`], and emits metadata
//! names/paths/routes only (never file body text).

use std::collections::{BTreeMap, BTreeSet};

use devmap_store::GenerationEdges;
use serde_json::Value;

use crate::cancel::{Cancel, QueryCancelled};
use crate::model::{RecoveryHint, RecoveryKind};

/// Maximum number of candidate suggestions returned in any recovery hint.
pub const MAX_RECOVERY_SUGGESTIONS: usize = 5;

/// Valid example Cypher query included in syntax refusal recovery hints.
pub const CYPHER_EXAMPLE_QUERY: &str =
    "MATCH (a)-[r:calls]->(b) WHERE contains(a.name, 'handler') RETURN a, b LIMIT 20";

/// Format a `(file, symbol)` pair consistently as `file::symbol` without
/// duplicating the file prefix when `symbol` is already qualified.
fn format_node_id(file: &str, symbol: &str) -> String {
    if file.is_empty() || symbol.starts_with(&format!("{file}::")) {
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

/// Bounded Levenshtein distance. Returns `None` if distance exceeds `max_dist`.
fn bounded_edit_distance(a: &str, b: &str, max_dist: usize) -> Option<usize> {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let m = a_chars.len();
    let n = b_chars.len();
    if m.abs_diff(n) > max_dist {
        return None;
    }
    if m == 0 {
        return (n <= max_dist).then_some(n);
    }
    if n == 0 {
        return (m <= max_dist).then_some(m);
    }

    let mut prev: Vec<usize> = (0..=n).collect();
    let mut curr: Vec<usize> = vec![0; n + 1];

    for i in 1..=m {
        curr[0] = i;
        let mut row_min = curr[0];
        for j in 1..=n {
            let cost = usize::from(a_chars[i - 1] != b_chars[j - 1]);
            let val = (prev[j] + 1).min(curr[j - 1] + 1).min(prev[j - 1] + cost);
            curr[j] = val;
            if val < row_min {
                row_min = val;
            }
        }
        if row_min > max_dist {
            return None;
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    let dist = prev[n];
    (dist <= max_dist).then_some(dist)
}

/// Compute a similarity score (0 = no match; higher is closer) between a
/// query string and a candidate string.
fn similarity_score(query_lower: &str, query_tokens: &[String], candidate: &str) -> u32 {
    if query_lower.is_empty() || candidate.is_empty() {
        return 0;
    }
    let cand_lower = candidate.to_ascii_lowercase();
    if cand_lower == query_lower {
        return 1000;
    }
    let mut score = 0u32;

    if cand_lower.starts_with(query_lower) {
        score = score.max(800);
    } else if cand_lower.ends_with(query_lower) {
        score = score.max(760);
    } else if cand_lower.contains(query_lower) {
        score = score.max(700);
    } else if query_lower.len() >= 3 && query_lower.contains(&cand_lower) && cand_lower.len() >= 3 {
        score = score.max(600);
    }

    // Bounded edit distance for typos and casing mismatches.
    let max_len = query_lower.len().max(cand_lower.len());
    let max_dist = (max_len / 3).clamp(1, 4);
    if let Some(dist) = bounded_edit_distance(query_lower, &cand_lower, max_dist) {
        let edit_score = 750u32.saturating_sub((dist as u32) * 120);
        score = score.max(edit_score);
    }

    // Token overlap for multi-part names, snake_case/camelCase, and paths.
    if !query_tokens.is_empty() {
        let cand_tokens = tokenize(&cand_lower);
        if !cand_tokens.is_empty() {
            let mut matched = 0u32;
            for qt in query_tokens {
                if cand_tokens.iter().any(|ct| {
                    ct == qt
                        || (qt.len() >= 3 && ct.contains(qt.as_str()))
                        || (ct.len() >= 3 && qt.contains(ct.as_str()))
                }) {
                    matched += 1;
                }
            }
            if matched > 0 {
                let ratio = (matched * 500) / (query_tokens.len().max(cand_tokens.len()) as u32);
                score = score.max(ratio.max(100));
            }
        }
    }

    score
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
    let query_lower = trimmed.to_ascii_lowercase();
    let bare_query_lower = bare_symbol(trimmed).to_ascii_lowercase();
    let query_tokens = tokenize(trimmed);
    let bare_tokens = tokenize(&bare_query_lower);

    // Collect distinct candidate node_ids with their best score.
    let mut scored: BTreeMap<String, u32> = BTreeMap::new();
    let mut step = 0usize;

    for reverse in [false, true] {
        for (symbol, ids) in index.symbols(reverse) {
            step += 1;
            cancel.check_every(step)?;

            let sym_bare = bare_symbol(symbol);
            // Quick check against the symbol name first before expanding per-file ids.
            let base_sym_score = similarity_score(&bare_query_lower, &bare_tokens, sym_bare)
                .max(similarity_score(&query_lower, &query_tokens, symbol));

            // If query has a path/qualifier, also score full `file::symbol`.
            let has_qualifier =
                trimmed.contains("::") || trimmed.contains('/') || trimmed.contains('.');
            if base_sym_score == 0 && !has_qualifier {
                continue;
            }

            let mut seen_files: BTreeSet<&str> = BTreeSet::new();
            for &id in ids {
                let file = if reverse {
                    index.target_file(id)
                } else {
                    index.source_file(id)
                };
                if !seen_files.insert(file) {
                    continue;
                }
                let node_id = format_node_id(file, symbol);
                let full_score = if has_qualifier {
                    base_sym_score.max(similarity_score(&query_lower, &query_tokens, &node_id))
                } else {
                    base_sym_score
                };
                if full_score > 0 {
                    scored
                        .entry(node_id)
                        .and_modify(|s| *s = (*s).max(full_score))
                        .or_insert(full_score);
                }
            }
        }
    }

    Ok(top_k_candidates(scored, MAX_RECOVERY_SUGGESTIONS))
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

    let mut scored: BTreeMap<String, u32> = BTreeMap::new();
    for (idx, path) in paths.iter().enumerate() {
        cancel.check_every(idx)?;
        let path_base = path.rsplit('/').next().unwrap_or(path);
        let full_score = similarity_score(&query_lower, &query_tokens, path);
        let base_score = similarity_score(&query_base, &base_tokens, path_base);
        let combined = full_score.max(base_score);
        if combined > 0 {
            scored
                .entry(path.clone())
                .and_modify(|s| *s = (*s).max(combined))
                .or_insert(combined);
        }
    }

    Ok(top_k_candidates(scored, MAX_RECOVERY_SUGGESTIONS))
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

    let mut scored: BTreeMap<String, u32> = BTreeMap::new();
    for route in routes {
        let id = route["id"].as_str().unwrap_or("");
        let path = route["path"].as_str().unwrap_or("");
        let label = if !id.is_empty() { id } else { path };
        if label.is_empty() {
            continue;
        }
        let id_score = similarity_score(&query_lower, &query_tokens, id);
        let path_score = similarity_score(&target_path, &path_tokens, path);
        let combined = id_score.max(path_score);
        if combined > 0 {
            scored
                .entry(label.to_string())
                .and_modify(|s| *s = (*s).max(combined))
                .or_insert(combined);
        }
    }

    top_k_candidates(scored, MAX_RECOVERY_SUGGESTIONS)
}

fn top_k_candidates(scored: BTreeMap<String, u32>, cap: usize) -> Vec<String> {
    let mut ranked: Vec<(u32, String)> = scored.into_iter().map(|(k, v)| (v, k)).collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    ranked.into_iter().take(cap).map(|(_, k)| k).collect()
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
         is unknown — retry with a larger max_depth"
    );
    let hint = RecoveryHint {
        kind: RecoveryKind::PathExhausted,
        message: format!(
            "Traversal stopped at {limits} after visiting {visited} nodes. Increase max_depth to search deeper."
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
}
