//! Pre-tokenization and BM25 helpers for the `ask_fts` SQLite FTS5 index.
//!
//! Single owner of the camelCase/acronym tokenization rules shared between
//! `devmap-store` (index-time population into `ask_fts`) and `devmap-query`
//! (query-time tokenization in `semantic.rs`, `ask.rs`, and `stacked.rs`).

use std::collections::{BTreeSet, HashMap};

/// Maximum number of pre-tokenized docstring terms stored per symbol in
/// `ask_fts`. Bounds on-disk SQLite database growth against pathological or
/// auto-generated docstrings while keeping full coverage of normal docstrings.
pub const MAX_ASK_FTS_DOCSTRING_TOKENS: usize = 256;

/// Column weights passed to SQLite FTS5 `bm25(ask_fts, name, qualified_name, docstring)`.
///
/// Bare symbol names carry the strongest signal (weight 2.0), while
/// `qualified_name` (which repeats the name plus file/module path) and
/// `docstring` carry weight 1.0.
pub const ASK_FTS_BM25_WEIGHT_NAME: f64 = 2.0;
pub const ASK_FTS_BM25_WEIGHT_QUALIFIED_NAME: f64 = 1.0;
pub const ASK_FTS_BM25_WEIGHT_DOCSTRING: f64 = 1.0;

/// Split an identifier or prose string into lowercase terms on camelCase and
/// non-alphanumerics.
///
/// `parseHTTPResponse` yields `parse`, `http`, `response`: the run of capitals
/// is one term, not three, because `HTTP` is a word and `H`, `T`, `T`, `P` are
/// not. Digits attach to the term they sit in, so `utf8` stays whole.
/// Single-character terms are dropped.
pub fn tokenize(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut terms: Vec<String> = Vec::new();
    let mut current = String::new();

    for index in 0..chars.len() {
        let ch = chars[index];
        if !ch.is_alphanumeric() {
            if !current.is_empty() {
                terms.push(std::mem::take(&mut current));
            }
            continue;
        }
        let previous_was_upper = index > 0 && chars[index - 1].is_uppercase();
        let next_is_lower = chars.get(index + 1).is_some_and(|next| next.is_lowercase());

        // Two boundaries, and the second is the one that matters. A
        // lower-to-upper transition ends a word (`computeFreshness`). Inside a
        // run of capitals, the boundary is *before the last one* when a
        // lowercase follows: `LLMCache` is `llm` + `cache`, and
        // `parseHTTPResponse` is `parse` + `http` + `response`.
        let starts_new_word =
            ch.is_uppercase() && !current.is_empty() && (!previous_was_upper || next_is_lower);
        if starts_new_word {
            terms.push(std::mem::take(&mut current));
        }
        current.extend(ch.to_lowercase());
    }
    if !current.is_empty() {
        terms.push(current);
    }
    // Single characters are dropped: `a`, `x`, `i` appear everywhere and
    // separate nothing.
    terms.retain(|term| term.chars().count() > 1);
    terms
}

/// Pre-tokenize `text` into space-separated lowercase terms suitable for
/// insertion into `ask_fts`, optionally truncating to `max_tokens`.
pub fn tokenize_for_fts(text: &str, max_tokens: Option<usize>) -> String {
    let mut terms = tokenize(text);
    if let Some(limit) = max_tokens {
        terms.truncate(limit);
    }
    terms.join(" ")
}

/// Build an FTS5 `MATCH` expression that matches any of `terms` (OR-ed quoted
/// tokens). Returns `None` when `terms` contains no valid non-empty tokens.
///
/// Every token is wrapped in double quotes with internal quotes doubled so
/// FTS5 reserved keywords (`AND`, `OR`, `NOT`, `NEAR`) and any punctuation are
/// treated as literal terms.
pub fn build_ask_match_query(terms: &[String]) -> Option<String> {
    let mut unique = BTreeSet::new();
    for term in terms {
        let trimmed = term.trim();
        if !trimmed.is_empty() && !trimmed.contains('\0') {
            unique.insert(trimmed);
        }
    }
    if unique.is_empty() {
        return None;
    }
    let parts: Vec<String> = unique
        .into_iter()
        .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
        .collect();
    Some(parts.join(" OR "))
}

/// Build an FTS5 `MATCH` expression restricting `build_ask_match_query` to
/// the `name` and `qualified_name` columns (excluding `docstring`).
pub fn build_ask_names_only_match_query(terms: &[String]) -> Option<String> {
    let inner = build_ask_match_query(terms)?;
    Some(format!("{{name qualified_name}} : ({inner})"))
}

/// Build an FTS5 `MATCH` expression for a single term probe.
pub fn build_single_term_match_query(term: &str) -> Option<String> {
    let trimmed = term.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    Some(format!("\"{}\"", trimmed.replace('"', "\"\"")))
}

/// Build an FTS5 `MATCH` expression for a single term probe restricted to
/// the `name` and `qualified_name` columns (excluding `docstring`).
pub fn build_single_term_names_only_match_query(term: &str) -> Option<String> {
    let inner = build_single_term_match_query(term)?;
    Some(format!("{{name qualified_name}} : {inner}"))
}

/// Convert SQLite FTS5's negative unbounded `bm25()` value into a strictly
/// positive finite `f32` score suitable for normalization and PageRank
/// personalization.
///
/// SQLite's `bm25()` returns more-negative numbers for stronger matches. On
/// degenerate tiny corpora where a term appears in more than half of all
/// documents, `bm25()` can be near zero or non-negative; clamping to a tiny
/// positive floor (`1e-6`) ensures every matching seed keeps positive mass.
pub fn positive_bm25_score(raw_bm25: f64) -> f32 {
    if !raw_bm25.is_finite() {
        return 1e-6;
    }
    let pos = (-raw_bm25).max(1e-6);
    pos as f32
}

/// Compute a positive Okapi BM25 score for a document whose pre-tokenized
/// columns are `(name_tokens, qname_tokens, doc_tokens)`, against corpus
/// statistics `(total_docs, avg_doc_len, doc_freqs)`.
///
/// When `names_only` is `true`, `doc_tokens` is ignored (both for term
/// frequency and document length), matching names-only semantic search.
///
/// Used both for scoped `ask` / semantic queries (where IDF must reflect the
/// scoped corpus rather than the whole store) and for stacked worktree delta
/// symbols merged alongside base `ask_fts` candidates.
#[allow(clippy::too_many_arguments)]
pub fn bm25_score_columns(
    query_terms: &[String],
    name_tokens: &str,
    qname_tokens: &str,
    doc_tokens: &str,
    total_docs: f64,
    avg_doc_len: f64,
    doc_freqs: &HashMap<String, f64>,
    names_only: bool,
) -> f32 {
    const K1: f64 = 1.2;
    const B: f64 = 0.75;

    let mut weighted_tf: HashMap<&str, f64> = HashMap::new();
    let mut doc_len = 0.0f64;

    let columns: [(&str, f64); 3] = [
        (name_tokens, ASK_FTS_BM25_WEIGHT_NAME),
        (qname_tokens, ASK_FTS_BM25_WEIGHT_QUALIFIED_NAME),
        (
            doc_tokens,
            if names_only {
                0.0
            } else {
                ASK_FTS_BM25_WEIGHT_DOCSTRING
            },
        ),
    ];

    for (col, weight) in columns {
        if weight == 0.0 {
            continue;
        }
        for tok in col.split_whitespace() {
            *weighted_tf.entry(tok).or_insert(0.0) += weight;
            doc_len += 1.0;
        }
    }

    if doc_len == 0.0 {
        return 0.0;
    }

    let avgdl = avg_doc_len.max(1.0);
    let n = total_docs.max(1.0);
    let mut seen_query = BTreeSet::new();
    let mut score = 0.0f64;
    let mut matched_any = false;

    for term in query_terms {
        if !seen_query.insert(term.as_str()) {
            continue;
        }
        let Some(&tf) = weighted_tf.get(term.as_str()) else {
            continue;
        };
        matched_any = true;
        let df = doc_freqs.get(term).copied().unwrap_or(1.0).min(n);
        // Smoothed Lucene-style BM25 IDF: always strictly positive even when
        // df == N on a small scoped corpus, while strongly rewarding rarer terms.
        let idf = (((n - df + 0.5) / (df + 0.5)) + 1.0).ln().max(1e-6);
        let denom = tf + K1 * (1.0 - B + B * (doc_len / avgdl));
        score += idf * (tf * (K1 + 1.0)) / denom;
    }

    if !matched_any {
        return 0.0;
    }
    score.max(1e-6) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenize_preserves_camelcase_and_acronyms() {
        assert_eq!(tokenize("computeFreshness"), vec!["compute", "freshness"]);
        assert_eq!(
            tokenize("parseHTTPResponse"),
            vec!["parse", "http", "response"]
        );
        assert_eq!(tokenize("LLMCache"), vec!["llm", "cache"]);
        assert_eq!(tokenize("decode_utf8_line"), vec!["decode", "utf8", "line"]);
        assert_eq!(tokenize("a x i foo"), vec!["foo"]);
    }

    #[test]
    fn tokenize_for_fts_truncates_when_bounded() {
        let text = "alpha beta gamma delta";
        assert_eq!(tokenize_for_fts(text, Some(2)), "alpha beta");
        assert_eq!(tokenize_for_fts(text, None), "alpha beta gamma delta");
    }

    #[test]
    fn build_ask_match_query_quotes_reserved_words() {
        let terms = vec!["or".to_string(), "not".to_string(), "cache".to_string()];
        assert_eq!(
            build_ask_match_query(&terms).as_deref(),
            Some("\"cache\" OR \"not\" OR \"or\"")
        );
    }

    #[test]
    fn build_ask_names_only_match_query_scopes_to_name_columns() {
        let terms = vec!["cache".to_string(), "or".to_string()];
        assert_eq!(
            build_ask_names_only_match_query(&terms).as_deref(),
            Some("{name qualified_name} : (\"cache\" OR \"or\")")
        );
        assert_eq!(
            build_single_term_names_only_match_query("cache").as_deref(),
            Some("{name qualified_name} : \"cache\"")
        );
        assert_eq!(build_ask_names_only_match_query(&[]), None);
        assert_eq!(build_single_term_names_only_match_query("   "), None);
    }

    #[test]
    fn bm25_score_columns_skips_docstring_in_names_only_mode() {
        let mut df = HashMap::new();
        df.insert("evict".to_string(), 1.0);
        df.insert("cache".to_string(), 1.0);
        let q_doc = vec!["evict".to_string()];
        let score_full = bm25_score_columns(
            &q_doc,
            "obscure name",
            "mod obscure name",
            "evict stale cache",
            10.0,
            6.0,
            &df,
            false,
        );
        let score_names_only = bm25_score_columns(
            &q_doc,
            "obscure name",
            "mod obscure name",
            "evict stale cache",
            10.0,
            6.0,
            &df,
            true,
        );
        assert!(score_full > 0.0);
        assert_eq!(score_names_only, 0.0);
    }

    #[test]
    fn positive_bm25_score_inverts_negative_scores() {
        assert!(positive_bm25_score(-12.5) > positive_bm25_score(-2.1));
        assert!(positive_bm25_score(0.0) > 0.0);
        assert!(positive_bm25_score(1.5) > 0.0);
    }
}
