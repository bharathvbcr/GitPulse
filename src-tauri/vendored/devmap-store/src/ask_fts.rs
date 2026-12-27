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

/// Maximum number of pre-tokenized body terms stored per symbol in
/// `ask_body_fts`. Bounds on-disk SQLite database growth and incremental write
/// latency while capturing string literals, error messages, and config keys.
pub const MAX_ASK_FTS_BODY_TOKENS: usize = 512;

/// Longest single token kept, in bytes, matching `dc-grep`'s lexical tokenizer.
/// Drops minified lines, base64 blobs, and pathological generated identifiers.
const MAX_ASK_FTS_TERM_BYTES: usize = 64;

/// Shortest single token kept, in characters.
const MIN_ASK_FTS_TERM_CHARS: usize = 2;

/// Column weights passed to SQLite FTS5 `bm25(ask_fts, name, qualified_name, docstring)`.
///
/// Bare symbol names carry the strongest signal (weight 2.0), while
/// `qualified_name` (which repeats the name plus file/module path) and
/// `docstring` carry weight 1.0.
pub const ASK_FTS_BM25_WEIGHT_NAME: f64 = 2.0;
pub const ASK_FTS_BM25_WEIGHT_QUALIFIED_NAME: f64 = 1.0;
pub const ASK_FTS_BM25_WEIGHT_DOCSTRING: f64 = 1.0;

/// Column weight for `ask_body_fts` (`bm25(ask_body_fts, body)`).
///
/// Kept strictly below `name` (2.0), `qualified_name` (1.0), and `docstring`
/// (1.0) so direct symbol-name matches stay above noisy body-only matches.
pub const ASK_FTS_BM25_WEIGHT_BODY: f64 = 0.5;

/// Split an identifier or prose string into lowercase terms, emitting both the
/// intact alphanumeric identifier and its split camelCase/acronym/digit parts,
/// matching `dc-grep`'s lexical tokenizer.
///
/// `parseHTTPResponse` yields `parsehttpresponse`, `parse`, `http`, `response`.
/// A run with no internal boundary (such as `cache`) is emitted only once.
/// Single-character terms and terms longer than 64 bytes are dropped.
pub fn tokenize(text: &str) -> Vec<String> {
    let mut terms: Vec<String> = Vec::new();
    visit_terms(text, usize::MAX, |term| {
        terms.push(if term.is_ascii() {
            term.to_ascii_lowercase()
        } else {
            term.to_lowercase()
        });
    });
    terms
}

/// Hand `visit` the first `limit` terms of `text` in order, not yet lowercased.
/// Reading stops with the term that reaches the limit.
fn visit_terms(text: &str, limit: usize, mut visit: impl FnMut(&str)) {
    let mut left = limit;
    let mut push = |raw: &str| {
        if left == 0
            || raw.len() > MAX_ASK_FTS_TERM_BYTES
            || (raw.len() < 4 * MIN_ASK_FTS_TERM_CHARS
                && raw.chars().count() < MIN_ASK_FTS_TERM_CHARS)
        {
            return left > 0;
        }
        visit(raw);
        left -= 1;
        left > 0
    };
    if limit == 0 {
        return;
    }
    for run in text.split(|c: char| {
        if c.is_ascii() {
            !c.is_ascii_alphanumeric()
        } else {
            !c.is_alphanumeric()
        }
    }) {
        if run.is_empty() {
            continue;
        }
        if !push(run) {
            return;
        }
        if run.is_ascii() {
            split_ascii_identifier(run, &mut |part| {
                push(part);
            });
        } else {
            split_identifier(run, &mut |part| {
                push(part);
            });
        }
    }
}

/// [`split_identifier`] for a run of ASCII letters and digits, which needs no
/// list of characters or cuts.
fn split_ascii_identifier(run: &str, emit: &mut impl FnMut(&str)) {
    let bytes = run.as_bytes();
    let mut from = 0usize;
    for at in 1..bytes.len() {
        let (current, next) = (bytes[at - 1], bytes[at]);
        let cut = if (current.is_ascii_lowercase() && next.is_ascii_uppercase())
            || (current.is_ascii_digit() != next.is_ascii_digit())
        {
            at
        } else if current.is_ascii_uppercase()
            && next.is_ascii_lowercase()
            && at > 1
            && bytes[at - 2].is_ascii_uppercase()
        {
            at - 1
        } else {
            continue;
        };
        if cut > from {
            emit(&run[from..cut]);
            from = cut;
        }
    }
    if from > 0 {
        emit(&run[from..]);
    }
}

/// Emit each part of one alphanumeric run split at case, acronym, and digit
/// boundaries. Emits nothing when `run` has no internal boundary so single
/// words are not emitted twice.
fn split_identifier(run: &str, emit: &mut impl FnMut(&str)) {
    let chars: Vec<(usize, char)> = run.char_indices().collect();
    let mut cuts: Vec<usize> = vec![0];
    for window in 0..chars.len().saturating_sub(1) {
        let (_, current) = chars[window];
        let (next_at, next) = chars[window + 1];
        let upper_run_then_word = current.is_uppercase()
            && next.is_lowercase()
            && window > 0
            && chars[window - 1].1.is_uppercase();
        let boundary = (current.is_lowercase() && next.is_uppercase())
            || (current.is_numeric() != next.is_numeric())
            || upper_run_then_word;
        if !boundary {
            continue;
        }
        let at = if upper_run_then_word {
            chars[window].0
        } else {
            next_at
        };
        if at > *cuts.last().unwrap_or(&0) {
            cuts.push(at);
        }
    }
    if cuts.len() < 2 {
        return;
    }
    cuts.push(run.len());
    for pair in cuts.windows(2) {
        let part = &run[pair[0]..pair[1]];
        if !part.is_empty() {
            emit(part);
        }
    }
}

/// Pre-tokenize `text` into space-separated lowercase terms suitable for
/// insertion into `ask_fts` or `ask_body_fts`, optionally truncating to
/// `max_tokens`.
pub fn tokenize_for_fts(text: &str, max_tokens: Option<usize>) -> String {
    let mut joined = String::new();
    visit_terms(text, max_tokens.unwrap_or(usize::MAX), |term| {
        if !joined.is_empty() {
            joined.push(' ');
        }
        if term.is_ascii() {
            let from = joined.len();
            joined.push_str(term);
            joined[from..].make_ascii_lowercase();
        } else {
            joined.push_str(&term.to_lowercase());
        }
    });
    joined
}

/// Extract bounded pre-tokenized body terms for a symbol's byte span
/// (`span_start..span_end`) within `source`, capped at
/// [`MAX_ASK_FTS_BODY_TOKENS`].
///
/// Clamps out-of-range or mid-codepoint offsets safely so callers never panic
/// on stale or synthetic spans.
///
/// The body is raw source, so a credential in it is redacted here, by the rule
/// a stored literal follows, before it is split into words.
pub fn extract_symbol_body_tokens(source: &str, span_start: usize, span_end: usize) -> String {
    if source.is_empty() || span_start >= span_end {
        return String::new();
    }
    let mut start = span_start.min(source.len());
    let mut end = span_end.min(source.len());
    while start > 0 && !source.is_char_boundary(start) {
        start -= 1;
    }
    while end > start && !source.is_char_boundary(end) {
        end -= 1;
    }
    if start >= end {
        return String::new();
    }
    // The callers leave out the files whose path makes every literal secret.
    let body = devmap_extract::secret::literal_value_for("", &source[start..end]);
    tokenize_for_fts(&body, Some(MAX_ASK_FTS_BODY_TOKENS))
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
    bm25_score_columns_with_body(
        query_terms,
        name_tokens,
        qname_tokens,
        doc_tokens,
        "",
        total_docs,
        avg_doc_len,
        doc_freqs,
        names_only,
    )
}

/// Compute a positive Okapi BM25 score across `(name, qualified_name, docstring,
/// body)` columns using explicit per-column weights so symbol-name matches stay
/// above noisy body-only matches.
///
/// When `names_only` is `true`, both `doc_tokens` and `body_tokens` are ignored.
#[allow(clippy::too_many_arguments)]
pub fn bm25_score_columns_with_body(
    query_terms: &[String],
    name_tokens: &str,
    qname_tokens: &str,
    doc_tokens: &str,
    body_tokens: &str,
    total_docs: f64,
    avg_doc_len: f64,
    doc_freqs: &HashMap<String, f64>,
    names_only: bool,
) -> f32 {
    const K1: f64 = 1.2;
    const B: f64 = 0.75;

    let mut weighted_tf: HashMap<&str, f64> = HashMap::new();
    let mut doc_len = 0.0f64;

    let columns: [(&str, f64); 4] = [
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
        (
            body_tokens,
            if names_only {
                0.0
            } else {
                ASK_FTS_BM25_WEIGHT_BODY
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
    fn tokenize_preserves_whole_and_split_camelcase_and_acronyms() {
        assert_eq!(
            tokenize("computeFreshness"),
            vec!["computefreshness", "compute", "freshness"]
        );
        assert_eq!(
            tokenize("parseHTTPResponse"),
            vec!["parsehttpresponse", "parse", "http", "response"]
        );
        assert_eq!(tokenize("LLMCache"), vec!["llmcache", "llm", "cache"]);
        assert_eq!(
            tokenize("decode_utf8_line"),
            vec!["decode", "utf8", "utf", "line"]
        );
        assert_eq!(tokenize("a x i foo"), vec!["foo"]);
        // Single-word lowercase run has no internal boundary and is emitted once.
        assert_eq!(tokenize("cache"), vec!["cache"]);
    }

    #[test]
    fn extract_symbol_body_tokens_bounds_and_clamps_spans() {
        let src = "fn f() { let msg = \"clouds.yaml missing\"; }\n";
        let toks = extract_symbol_body_tokens(src, 0, src.len());
        assert!(toks.contains("clouds"), "{toks}");
        assert!(toks.contains("yaml"), "{toks}");
        assert!(toks.contains("missing"), "{toks}");
        // Out-of-range end clamps safely without panicking.
        assert_eq!(extract_symbol_body_tokens(src, 0, src.len() + 100), toks);
        assert_eq!(extract_symbol_body_tokens(src, 10, 5), "");

        // Token cap is enforced strictly.
        let many: String = (0..1000).map(|i| format!("tok{i} ")).collect();
        let capped = extract_symbol_body_tokens(&many, 0, many.len());
        assert_eq!(capped.split_whitespace().count(), MAX_ASK_FTS_BODY_TOKENS);
    }

    /// The ASCII reading of a run is a shortcut: it cuts where the reading of
    /// any alphabet does, and a bound only shortens the answer.
    #[test]
    fn an_ascii_run_is_cut_where_any_run_is() {
        let alphabet = ['a', 'b', 'A', 'B', '1', '2'];
        let mut runs = vec![String::new()];
        for from in 0..alphabet.len().pow(5) {
            let mut at = from;
            let run: String = (0..5)
                .map(|_| {
                    let letter = alphabet[at % alphabet.len()];
                    at /= alphabet.len();
                    letter
                })
                .collect();
            runs.extend((1..=5).map(|len| run[..len].to_string()));
        }
        for run in &runs {
            let (mut any, mut ascii) = (Vec::new(), Vec::new());
            split_identifier(run, &mut |part| any.push(part.to_string()));
            split_ascii_identifier(run, &mut |part| ascii.push(part.to_string()));
            assert_eq!(any, ascii, "{run}");
        }
        let text = "parseHTTPResponse2x \u{c9}t\u{e9}Cache a \u{4e2d} \u{4e2d}\u{6587} x9 ID";
        let terms = tokenize(text);
        for limit in 0..terms.len() + 2 {
            let kept = &terms[..limit.min(terms.len())];
            assert_eq!(tokenize_for_fts(text, Some(limit)), kept.join(" "));
        }
        assert_eq!(tokenize_for_fts(text, None), terms.join(" "));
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
