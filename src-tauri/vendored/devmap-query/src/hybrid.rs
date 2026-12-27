//! Asymmetric-list-safe, score-calibrated hybrid fusion for `devmap ask`.
//!
//! Combines ranked file lists from `dc-grep::ranked_search` (body-text BM25
//! over `lexical.bin`) and `StoreQueryEngine::ask` (symbol-name/docstring FTS5
//! + bidirectional deterministic call-graph PPR).
//!
//! Naive unweighted `k=60` RRF allows weak dual-list overlaps (e.g. rank 50 in
//! lexical + rank 8 in ask: `1/110 + 1/68 = 0.02380`) to outrank a strong
//! single-list rank-1 hit (`1/61 = 0.01639`). Calibrated fusion prevents that
//! regression by:
//!   1. Capping both lists to a symmetric fusion depth window
//!      (`min_non_empty_len.clamp(min_symmetric_depth, max_symmetric_depth)`).
//!   2. Using a sharper rank decay (`k = 10.0`), optional normalized score
//!      calibration (`score_alpha = 0.25`), and bounded secondary overlap
//!      (`max(c_i) + overlap_scale * sum(c_rest)` with `overlap_scale = 0.35`).
//!   3. Preserving tail items beyond the symmetric window strictly below the
//!      window's minimum score without letting tail items boost weak overlaps.
//!   4. Breaking all score ties deterministically by ascending repository-
//!      relative file path.

use std::collections::{BTreeMap, HashSet};

/// Default rank decay constant `k` for calibrated fusion.
pub const CALIBRATED_FUSION_K: f64 = 10.0;

/// Weight on the primary list (lexical body-text `dc-grep::ranked_search`).
pub const CALIBRATED_PRIMARY_WEIGHT: f64 = 1.15;

/// Weight on secondary lists (symbol-graph `devmap ask`).
pub const CALIBRATED_SECONDARY_WEIGHT: f64 = 1.0;

/// Scaling factor applied to non-maximum list contributions on dual-list
/// overlaps so weak overlaps cannot outrank a strong single-list rank-1 hit.
pub const CALIBRATED_OVERLAP_SCALE: f64 = 0.35;

/// Share of per-list contribution modulated by max-normalized raw score when
/// raw scores are available (`cal = (1 - alpha) + alpha * (score / max_score)`).
pub const CALIBRATED_SCORE_ALPHA: f64 = 0.25;

/// Lower bound on the symmetric fusion depth window.
pub const CALIBRATED_MIN_SYMMETRIC_DEPTH: usize = 20;

/// Upper bound on the symmetric fusion depth window.
pub const CALIBRATED_MAX_SYMMETRIC_DEPTH: usize = 50;

/// Maximum number of ranked files requested from `dc-grep::ranked_search` and
/// collected from `devmap ask` prior to fusion.
pub const HYBRID_CANDIDATE_DEPTH: usize = 100;

/// One candidate file in an input ranked list, with an optional raw ranker
/// score (e.g. BM25 or blended lexical+PPR score).
#[derive(Debug, Clone, PartialEq)]
pub struct ScoredPath {
    pub path: String,
    pub score: Option<f64>,
}

impl ScoredPath {
    pub fn with_score(path: impl Into<String>, score: f64) -> Self {
        Self {
            path: path.into(),
            score: Some(score),
        }
    }

    pub fn rank_only(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            score: None,
        }
    }
}

/// Parameters controlling calibrated hybrid fusion.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FusionConfig {
    pub k: f64,
    pub primary_weight: f64,
    pub secondary_weight: f64,
    pub overlap_scale: f64,
    pub score_alpha: f64,
    pub min_symmetric_depth: usize,
    pub max_symmetric_depth: usize,
}

impl Default for FusionConfig {
    fn default() -> Self {
        Self {
            k: CALIBRATED_FUSION_K,
            primary_weight: CALIBRATED_PRIMARY_WEIGHT,
            secondary_weight: CALIBRATED_SECONDARY_WEIGHT,
            overlap_scale: CALIBRATED_OVERLAP_SCALE,
            score_alpha: CALIBRATED_SCORE_ALPHA,
            min_symmetric_depth: CALIBRATED_MIN_SYMMETRIC_DEPTH,
            max_symmetric_depth: CALIBRATED_MAX_SYMMETRIC_DEPTH,
        }
    }
}

/// Fuse two or more ranked lists using asymmetric-list-safe, score-calibrated
/// fusion.
///
/// The first list (`lists[0]`) receives `config.primary_weight`; subsequent
/// lists receive `config.secondary_weight`. Ties are always broken
/// deterministically by ascending repository-relative file path.
pub fn fuse_calibrated(lists: &[&[ScoredPath]], config: &FusionConfig) -> Vec<(String, f64)> {
    // Deduplicate each input list, preserving first occurrence.
    let deduped: Vec<Vec<&ScoredPath>> = lists
        .iter()
        .map(|list| {
            let mut seen: HashSet<&str> = HashSet::with_capacity(list.len());
            list.iter()
                .filter(|item| !item.path.is_empty() && seen.insert(item.path.as_str()))
                .collect()
        })
        .collect();

    let non_empty: Vec<(usize, &Vec<&ScoredPath>)> = deduped
        .iter()
        .enumerate()
        .filter(|(_, list)| !list.is_empty())
        .collect();

    if non_empty.is_empty() {
        return Vec::new();
    }

    let k = config.k.max(1e-6);
    let weight_for = |list_idx: usize| -> f64 {
        if list_idx == 0 {
            config.primary_weight
        } else {
            config.secondary_weight
        }
    };

    // Single non-empty list: preserve its calibrated score order directly.
    if non_empty.len() == 1 {
        let (list_idx, list) = non_empty[0];
        let w = weight_for(list_idx);
        let max_score = max_positive_score(list);
        let mut out: Vec<(String, f64)> = list
            .iter()
            .enumerate()
            .map(|(idx, item)| {
                let rank = (idx + 1) as f64;
                let cal = score_calibration(item.score, max_score, config.score_alpha);
                (item.path.clone(), w * cal / (k + rank))
            })
            .collect();
        out.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        return out;
    }

    // Symmetric depth window across all non-empty lists.
    let min_len = non_empty
        .iter()
        .map(|(_, list)| list.len())
        .min()
        .unwrap_or(0);
    let sym_depth = min_len.clamp(config.min_symmetric_depth, config.max_symmetric_depth);

    let mut contribs: BTreeMap<&str, Vec<f64>> = BTreeMap::new();
    for &(list_idx, list) in &non_empty {
        let w = weight_for(list_idx);
        let max_score = max_positive_score(list);
        for (idx, item) in list.iter().take(sym_depth).enumerate() {
            let rank = (idx + 1) as f64;
            let cal = score_calibration(item.score, max_score, config.score_alpha);
            contribs
                .entry(item.path.as_str())
                .or_default()
                .push(w * cal / (k + rank));
        }
    }

    let mut scores: BTreeMap<&str, f64> = BTreeMap::new();
    let mut min_window_score = f64::INFINITY;
    for (path, mut cs) in contribs {
        cs.sort_by(|a, b| b.total_cmp(a));
        let primary = cs[0];
        let secondary_sum: f64 = cs[1..].iter().sum();
        let fused = primary + config.overlap_scale * secondary_sum;
        if fused < min_window_score {
            min_window_score = fused;
        }
        scores.insert(path, fused);
    }
    if !min_window_score.is_finite() {
        min_window_score = 1.0;
    }

    // Tail items beyond `sym_depth`: preserve recall without allowing tail
    // entries to boost already-scored window items.
    for &(list_idx, list) in &non_empty {
        if list.len() <= sym_depth {
            continue;
        }
        let w = weight_for(list_idx);
        let max_score = max_positive_score(list);
        for (offset, item) in list[sym_depth..].iter().enumerate() {
            if scores.contains_key(item.path.as_str()) {
                continue;
            }
            let rank = (sym_depth + offset + 1) as f64;
            let cal = score_calibration(item.score, max_score, config.score_alpha);
            let tail_score = min_window_score * 0.5 * (w * cal / (k + rank));
            scores
                .entry(item.path.as_str())
                .and_modify(|existing| {
                    if tail_score > *existing {
                        *existing = tail_score;
                    }
                })
                .or_insert(tail_score);
        }
    }

    let mut out: Vec<(String, f64)> = scores
        .into_iter()
        .map(|(path, score)| (path.to_string(), score))
        .collect();
    out.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out
}

fn max_positive_score(list: &[&ScoredPath]) -> Option<f64> {
    let mut max = 0.0f64;
    let mut any = false;
    for item in list {
        if let Some(s) = item.score {
            if s.is_finite() && s > 0.0 {
                any = true;
                if s > max {
                    max = s;
                }
            }
        }
    }
    any.then_some(max)
}

fn score_calibration(score: Option<f64>, max_score: Option<f64>, alpha: f64) -> f64 {
    let (Some(s), Some(max_s)) = (score, max_score) else {
        return 1.0;
    };
    if !s.is_finite() || max_s <= 0.0 {
        return 1.0;
    }
    let norm = (s / max_s).clamp(0.0, 1.0);
    let alpha = alpha.clamp(0.0, 1.0);
    (1.0 - alpha) + alpha * norm
}

/// Honesty caveat attached when `lexical.bin` is missing or unreadable and
/// `devmap ask` degrades to standalone symbol+call-graph ranking.
pub fn lexical_unavailable_caveat(reason: &str) -> String {
    let detail = reason.trim();
    if detail.is_empty() {
        "lexical body index (lexical.bin) unavailable; results reflect symbol names, docstrings, \
         and call graph only"
            .to_string()
    } else {
        format!(
            "lexical body index (lexical.bin) unavailable ({detail}); results reflect symbol \
             names, docstrings, and call graph only"
        )
    }
}

/// Honesty caveat attached when `lexical.bin` fails freshness checks (every
/// returned lexical hit is stale on disk) and `devmap ask` degrades to
/// standalone symbol+call-graph ranking.
pub fn lexical_stale_caveat() -> String {
    "lexical body index (lexical.bin) is stale on disk; results reflect symbol names, docstrings, \
     and call graph only"
        .to_string()
}

/// `dc_grep::ranked_search` as `ask` consumes it.
///
/// With no published index, `dc_grep` scores a live scan of the tree and `ask`
/// throws that answer away (`fallback_used` with nothing indexed). So when the
/// manifest is absent the scan is first capped to one file and one
/// millisecond; only an answer `ask` would discard is taken from that call.
/// Anything else is asked again with the default bounds.
#[doc(hidden)]
pub fn ranked_lexical(
    root: &std::path::Path,
    query: &str,
) -> Result<dc_grep::RankedResponse, String> {
    let search = |fallback_max_files, fallback_max_duration_ms| {
        dc_grep::ranked_search(&dc_grep::RankedRequest {
            query: query.to_string(),
            root: root.to_path_buf(),
            path: String::new(),
            max_results: HYBRID_CANDIDATE_DEPTH,
            fallback_max_files,
            fallback_max_duration_ms,
        })
    };
    if !root.join(".devcouncil/dcgrep/manifest.json").exists() {
        let probe = search(1, 1)?;
        if probe.fallback_used && probe.files_indexed == 0 {
            return Ok(probe);
        }
    }
    search(0, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rank_1_single_list_lexical_hit_beats_rank_50_plus_rank_8_overlap() {
        // List A (dc-grep): target_rank1 at rank 1 with strong score; noisy_overlap at rank 50.
        let mut lex: Vec<ScoredPath> = Vec::with_capacity(60);
        lex.push(ScoredPath::with_score("src/target_rank1.ts", 18.5));
        for i in 2..=49 {
            lex.push(ScoredPath::with_score(
                format!("src/lex_{i:02}.ts"),
                10.0 / i as f64,
            ));
        }
        lex.push(ScoredPath::with_score("src/noisy_overlap.ts", 0.4));
        for i in 51..=60 {
            lex.push(ScoredPath::with_score(
                format!("src/lex_{i:02}.ts"),
                0.3 / i as f64,
            ));
        }

        // List B (devmap ask): noisy_overlap at rank 8.
        let mut ask: Vec<ScoredPath> = Vec::with_capacity(10);
        for i in 1..=7 {
            ask.push(ScoredPath::with_score(
                format!("src/ask_{i:02}.ts"),
                1.0 - (i as f64 * 0.08),
            ));
        }
        ask.push(ScoredPath::with_score("src/noisy_overlap.ts", 0.35));
        ask.push(ScoredPath::with_score("src/ask_09.ts", 0.25));
        ask.push(ScoredPath::with_score("src/ask_10.ts", 0.20));

        let fused = fuse_calibrated(&[&lex, &ask], &FusionConfig::default());
        assert_eq!(
            fused[0].0,
            "src/target_rank1.ts",
            "rank-1 single-list lexical hit must stay rank 1, got top 5: {:?}",
            &fused[..5.min(fused.len())]
        );
        let overlap_pos = fused
            .iter()
            .position(|(p, _)| p == "src/noisy_overlap.ts")
            .expect("noisy_overlap present");
        assert!(
            overlap_pos > 0,
            "weak rank-50 + rank-8 overlap must never beat rank-1 single-list hit"
        );
    }

    #[test]
    fn rank_1_beats_rank_50_plus_rank_8_even_with_equal_deep_lists_and_rank_only() {
        let mut lex: Vec<ScoredPath> = (1..=60)
            .map(|i| {
                let path = match i {
                    1 => "src/target_rank1.ts".to_string(),
                    50 => "src/noisy_overlap.ts".to_string(),
                    _ => format!("src/lex_{i:02}.ts"),
                };
                ScoredPath::rank_only(path)
            })
            .collect();
        let ask: Vec<ScoredPath> = (1..=60)
            .map(|i| {
                let path = if i == 8 {
                    "src/noisy_overlap.ts".to_string()
                } else {
                    format!("src/ask_{i:02}.ts")
                };
                ScoredPath::rank_only(path)
            })
            .collect();
        let fused = fuse_calibrated(&[&lex, &ask], &FusionConfig::default());
        assert_eq!(fused[0].0, "src/target_rank1.ts");
        lex.truncate(60);
    }

    #[test]
    fn strong_dual_list_agreement_beats_single_list_rank_1() {
        let lex = vec![
            ScoredPath::with_score("src/only_lex.rs", 10.0),
            ScoredPath::with_score("src/agreed.rs", 9.5),
        ];
        let ask = vec![
            ScoredPath::with_score("src/only_ask.rs", 1.0),
            ScoredPath::with_score("src/agreed.rs", 0.95),
        ];
        let fused = fuse_calibrated(&[&lex, &ask], &FusionConfig::default());
        assert_eq!(
            fused[0].0, "src/agreed.rs",
            "strong rank-2 + rank-2 dual-list agreement should rise to rank 1: {fused:?}"
        );
    }

    #[test]
    fn ties_break_deterministically_by_path() {
        let a = vec![ScoredPath::rank_only("z/file.rs")];
        let b = vec![ScoredPath::rank_only("a/file.rs")];
        let cfg = FusionConfig {
            primary_weight: 1.0,
            secondary_weight: 1.0,
            ..FusionConfig::default()
        };
        let first = fuse_calibrated(&[&a, &b], &cfg);
        let second = fuse_calibrated(&[&a, &b], &cfg);
        assert_eq!(first, second);
        assert_eq!(first[0].0, "a/file.rs");
        assert_eq!(first[1].0, "z/file.rs");
    }

    #[test]
    fn single_non_empty_list_preserves_order() {
        let lex = vec![
            ScoredPath::with_score("src/first.rs", 5.0),
            ScoredPath::with_score("src/second.rs", 3.0),
        ];
        let empty: Vec<ScoredPath> = Vec::new();
        let fused = fuse_calibrated(&[&lex, &empty], &FusionConfig::default());
        let paths: Vec<&str> = fused.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(paths, vec!["src/first.rs", "src/second.rs"]);
    }
}
