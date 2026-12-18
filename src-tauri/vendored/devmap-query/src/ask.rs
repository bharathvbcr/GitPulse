//! Plain-language find over names, docstrings, and the call graph.
//!
//! [`search_semantic`](crate::StoreQueryEngine::search_semantic) ranks names
//! only. A question about behaviour is a different question, so it gets its own
//! path: TF-IDF over names plus docstrings when present, then personalized
//! PageRank over stored call edges. Nothing is stored — no body index, no
//! second derived table.

use std::collections::{HashMap, HashSet};

use devmap_extract::model::{EdgeKind, Extraction};
use devmap_store::GenerationEdges;

use crate::cancel::{Cancel, QueryCancelled};
use crate::rung::Rung;

/// Restart (teleport) probability for personalized PageRank.
pub const ASK_RESTART: f32 = 0.25;

/// Hard iteration cap. Cancellation is checked each step; this bound is what
/// keeps a dense call graph from running unbounded even when nobody cancels.
pub const ASK_MAX_ITERS: usize = 32;

/// Default edge floor: the deterministic rung.
///
/// Edges below this are excluded unless the caller passes a lower
/// `min_confidence`. Speculative-only seed neighbourhoods therefore come back
/// empty at the default, with an explicit withheld line rather than a silent
/// zero.
pub const ASK_DEFAULT_MIN_CONFIDENCE: f32 = {
    // `Rung::Deterministic.floor_millis()` is 1000; keep the float here so the
    // IPC/CLI defaults name the same constant the walk uses.
    Rung::Deterministic.floor_millis() as f32 / 1000.0
};

/// Share of a hit's final score that is its lexical match; the rest is its
/// personalized PageRank. Both are normalised to the best in the answer first.
///
/// With SQLite FTS5 `bm25()` (inverted to positive scores via
/// [`devmap_store::ask_fts::positive_bm25_score`] and max-normalised to
/// `(0, 1]`), a 0.7 lexical weight keeps strong multi-term name/docstring
/// matches ahead of central single-term hub helpers while allowing call-graph
/// centrality to break ties among comparable lexical hits.
pub const ASK_LEXICAL_WEIGHT: f32 = 0.7;

/// Maximum number of top BM25 candidates fetched from `ask_fts` per `ask`
/// query before personalized PageRank re-ranking.
pub const ASK_FTS_CANDIDATE_LIMIT: usize = 512;

/// Maximum BFS hop depth from seed symbols when building the local call-graph
/// neighborhood for personalized PageRank.
pub const ASK_NEIGHBORHOOD_MAX_DEPTH: usize = 3;

/// Hard cap on nodes expanded in the local call-graph neighborhood for
/// personalized PageRank so dense graphs remain bounded.
pub const ASK_NEIGHBORHOOD_MAX_NODES: usize = 4_096;

/// Maximum number of non-seed call-graph neighbors promoted by personalized
/// PageRank into the ranked candidate set.
pub const ASK_MAX_PROMOTED_NEIGHBORS: usize = 64;

/// Relative transition weight for reverse (inbound caller) edges in
/// bidirectional personalized PageRank compared to outbound callee edges (1.0).
///
/// Keeps forward call-flow centrality strictly stronger than reverse flow while
/// still propagating positive PPR mass to deterministic inbound callers.
pub const ASK_INBOUND_EDGE_WEIGHT: f32 = 0.5;

/// The words a plain-language question is phrased in, which name nothing in a
/// code base. Dropped from an `ask` query before scoring, so "where does the
/// Go backend decode …" seeds on what it asks about rather than on every
/// symbol that happens to contain "where" or "does".
///
/// Function words only. A word that also names code — `get`, `load`,
/// `handle`, `code` — is a term and stays.
const QUESTION_WORDS: &[&str] = &[
    "about", "an", "and", "are", "at", "be", "been", "by", "can", "could", "did", "do", "does",
    "for", "from", "how", "in", "into", "is", "it", "its", "of", "on", "or", "should", "that",
    "the", "their", "there", "these", "this", "those", "to", "was", "we", "were", "what", "when",
    "where", "which", "who", "whom", "whose", "why", "with", "would",
];

/// The terms of an `ask` question: [`crate::semantic::tokenize`], minus
/// [`QUESTION_WORDS`] — unless that would leave nothing, in which case the
/// question *is* its words and every term stays (`ask "where"` still searches
/// for "where").
pub fn question_terms(query: &str) -> Vec<String> {
    let terms = crate::semantic::tokenize(query);
    let content: Vec<String> = terms
        .iter()
        .filter(|term| !QUESTION_WORDS.contains(&term.as_str()))
        .cloned()
        .collect();
    if content.is_empty() {
        terms
    } else {
        content
    }
}

/// One seed text for TF-IDF: bare name, qualified name, and docstring when set.
pub fn seed_text(name: &str, qualified_name: &str, docstring: Option<&str>) -> String {
    match docstring.map(str::trim).filter(|text| !text.is_empty()) {
        Some(doc) => format!("{name} {qualified_name} {doc}"),
        None => format!("{name} {qualified_name}"),
    }
}

/// Docstrings keyed by qualified name, only where the extraction carried one.
pub fn docstring_by_qualified_name(extractions: &[Extraction]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for extraction in extractions {
        for symbol in &extraction.symbols {
            if let Some(doc) = symbol
                .docstring
                .as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty())
            {
                map.insert(symbol.qualified_name.clone(), doc.to_string());
            }
        }
    }
    map
}

/// Call-edge adjacency among `nodes`, under `min_confidence`, Calls only.
///
/// Returns `(outbound neighbor indices, any_call_touched_seed,
/// admitted_call_touched_seed)`. The two booleans let the caller distinguish
/// "no edges exist" from "edges exist but every one was below the floor".
pub fn call_adjacency(
    index: &GenerationEdges,
    nodes: &[String],
    seeds: &HashSet<&str>,
    min_confidence: f32,
) -> (Vec<Vec<usize>>, bool, bool) {
    let mut rank: HashMap<&str, usize> = HashMap::with_capacity(nodes.len());
    for (i, name) in nodes.iter().enumerate() {
        rank.insert(name.as_str(), i);
    }
    let mut outbound: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    let mut any_call_touched_seed = false;
    let mut admitted_call_touched_seed = false;

    for id in 0..index.len() as u32 {
        if index.kind(id) != EdgeKind::Calls {
            continue;
        }
        let source = index.source_symbol(id);
        let target = index.target_symbol(id);
        let touches_seed = seeds.contains(source) || seeds.contains(target);
        if touches_seed {
            any_call_touched_seed = true;
        }
        if !index.admits(id, min_confidence) {
            continue;
        }
        if touches_seed {
            admitted_call_touched_seed = true;
        }
        let Some(&from) = rank.get(source) else {
            continue;
        };
        let Some(&to) = rank.get(target) else {
            continue;
        };
        if from != to {
            outbound[from].push(to);
        }
    }
    for neighbours in &mut outbound {
        neighbours.sort_unstable();
        neighbours.dedup();
    }
    (outbound, any_call_touched_seed, admitted_call_touched_seed)
}

/// Build bidirectional call-edge adjacency over the local call-graph
/// neighborhood reachable from `seed_names` (traversing both outbound
/// `from_source_symbol` and inbound `into_target_symbol` admitted
/// `EdgeKind::Calls` edges, up to [`ASK_NEIGHBORHOOD_MAX_DEPTH`] hops and
/// [`ASK_NEIGHBORHOOD_MAX_NODES`] nodes), rather than scanning every edge in
/// the repository.
///
/// Returns `(nodes, adjacency, any_call_touched_seed, admitted_call_touched_seed)`.
#[allow(clippy::type_complexity)]
pub fn call_neighborhood_adjacency(
    index: &GenerationEdges,
    seed_names: &[String],
    scope: Option<&crate::scope::ResolvedScope>,
    min_confidence: f32,
    cancel: &Cancel,
) -> Result<(Vec<String>, Vec<Vec<usize>>, bool, bool), QueryCancelled> {
    use std::collections::VecDeque;

    let mut nodes: Vec<String> = Vec::with_capacity(seed_names.len());
    let mut node_rank: HashMap<String, usize> = HashMap::with_capacity(seed_names.len());
    let mut queue: VecDeque<(usize, usize)> = VecDeque::with_capacity(seed_names.len());

    let mut any_call_touched_seed = false;
    let mut admitted_call_touched_seed = false;

    let edge_in_scope = |id: u32| -> bool {
        scope.is_none_or(|s| s.contains(index.source_file(id)) && s.contains(index.target_file(id)))
    };

    for (i, seed) in seed_names.iter().enumerate() {
        cancel.check_every(i)?;
        if !node_rank.contains_key(seed) {
            let idx = nodes.len();
            nodes.push(seed.clone());
            node_rank.insert(seed.clone(), idx);
            queue.push_back((idx, 0));
        }
        // Check both outgoing and incoming Calls edges touching this seed so
        // `any_call_touched_seed` / `admitted_call_touched_seed` reflect
        // deterministic edge availability.
        for &id in index
            .from_source_symbol(seed)
            .iter()
            .chain(index.into_target_symbol(seed).iter())
        {
            if index.kind(id) != EdgeKind::Calls {
                continue;
            }
            any_call_touched_seed = true;
            if index.admits(id, min_confidence) {
                admitted_call_touched_seed = true;
            }
        }
    }

    if any_call_touched_seed && !admitted_call_touched_seed {
        return Ok((Vec::new(), Vec::new(), true, false));
    }

    let mut adjacency: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    let mut steps = 0usize;
    while let Some((cur_idx, depth)) = queue.pop_front() {
        steps += 1;
        cancel.check_every(steps)?;
        if depth >= ASK_NEIGHBORHOOD_MAX_DEPTH {
            continue;
        }
        let cur_name = nodes[cur_idx].clone();

        // Outbound deterministic Calls edges (`cur_name -> target`).
        for &id in index.from_source_symbol(&cur_name) {
            if index.kind(id) != EdgeKind::Calls
                || !index.admits(id, min_confidence)
                || !edge_in_scope(id)
            {
                continue;
            }
            let target = index.target_symbol(id);
            let to_idx = if let Some(&existing) = node_rank.get(target) {
                existing
            } else if nodes.len() < ASK_NEIGHBORHOOD_MAX_NODES {
                let idx = nodes.len();
                nodes.push(target.to_string());
                node_rank.insert(target.to_string(), idx);
                adjacency.push(Vec::new());
                queue.push_back((idx, depth + 1));
                idx
            } else {
                continue;
            };
            if cur_idx != to_idx {
                adjacency[cur_idx].push(to_idx);
                adjacency[to_idx].push(cur_idx);
            }
        }

        // Inbound deterministic Calls edges (`source -> cur_name`).
        for &id in index.into_target_symbol(&cur_name) {
            if index.kind(id) != EdgeKind::Calls
                || !index.admits(id, min_confidence)
                || !edge_in_scope(id)
            {
                continue;
            }
            let source = index.source_symbol(id);
            let from_idx = if let Some(&existing) = node_rank.get(source) {
                existing
            } else if nodes.len() < ASK_NEIGHBORHOOD_MAX_NODES {
                let idx = nodes.len();
                nodes.push(source.to_string());
                node_rank.insert(source.to_string(), idx);
                adjacency.push(Vec::new());
                queue.push_back((idx, depth + 1));
                idx
            } else {
                continue;
            };
            if cur_idx != from_idx {
                adjacency[cur_idx].push(from_idx);
                adjacency[from_idx].push(cur_idx);
            }
        }
    }

    for neighbours in &mut adjacency {
        neighbours.sort_unstable();
        neighbours.dedup();
    }

    Ok((
        nodes,
        adjacency,
        any_call_touched_seed,
        admitted_call_touched_seed,
    ))
}

/// Build weighted bidirectional call-edge adjacency over the local call-graph
/// neighborhood reachable from `seed_names` (outbound `from_source_symbol`
/// with weight `1.0`, inbound `into_target_symbol` with weight
/// [`ASK_INBOUND_EDGE_WEIGHT`]), bounded by [`ASK_NEIGHBORHOOD_MAX_DEPTH`] and
/// [`ASK_NEIGHBORHOOD_MAX_NODES`].
///
/// Returns `(nodes, weighted_adj, any_call_touched_seed, admitted_call_touched_seed)`.
#[allow(clippy::type_complexity)]
pub fn call_neighborhood_weighted_adjacency(
    index: &GenerationEdges,
    seed_names: &[String],
    scope: Option<&crate::scope::ResolvedScope>,
    min_confidence: f32,
    cancel: &Cancel,
) -> Result<(Vec<String>, Vec<Vec<(usize, f32)>>, bool, bool), QueryCancelled> {
    use std::collections::VecDeque;

    let mut nodes: Vec<String> = Vec::with_capacity(seed_names.len());
    let mut node_rank: HashMap<String, usize> = HashMap::with_capacity(seed_names.len());
    let mut queue: VecDeque<(usize, usize)> = VecDeque::with_capacity(seed_names.len());

    let mut any_call_touched_seed = false;
    let mut admitted_call_touched_seed = false;

    let edge_in_scope = |id: u32| -> bool {
        scope.is_none_or(|s| s.contains(index.source_file(id)) && s.contains(index.target_file(id)))
    };

    for (i, seed) in seed_names.iter().enumerate() {
        cancel.check_every(i)?;
        if !node_rank.contains_key(seed) {
            let idx = nodes.len();
            nodes.push(seed.clone());
            node_rank.insert(seed.clone(), idx);
            queue.push_back((idx, 0));
        }
        for &id in index
            .from_source_symbol(seed)
            .iter()
            .chain(index.into_target_symbol(seed).iter())
        {
            if index.kind(id) != EdgeKind::Calls {
                continue;
            }
            any_call_touched_seed = true;
            if index.admits(id, min_confidence) {
                admitted_call_touched_seed = true;
            }
        }
    }

    if any_call_touched_seed && !admitted_call_touched_seed {
        return Ok((Vec::new(), Vec::new(), true, false));
    }

    let mut weighted: Vec<Vec<(usize, f32)>> = vec![Vec::new(); nodes.len()];
    let mut steps = 0usize;
    while let Some((cur_idx, depth)) = queue.pop_front() {
        steps += 1;
        cancel.check_every(steps)?;
        if depth >= ASK_NEIGHBORHOOD_MAX_DEPTH {
            continue;
        }
        let cur_name = nodes[cur_idx].clone();

        // Outbound deterministic Calls edges (`cur_name -> target`): weight 1.0 forward,
        // `ASK_INBOUND_EDGE_WEIGHT` reverse.
        for &id in index.from_source_symbol(&cur_name) {
            if index.kind(id) != EdgeKind::Calls
                || !index.admits(id, min_confidence)
                || !edge_in_scope(id)
            {
                continue;
            }
            let target = index.target_symbol(id);
            let to_idx = if let Some(&existing) = node_rank.get(target) {
                existing
            } else if nodes.len() < ASK_NEIGHBORHOOD_MAX_NODES {
                let idx = nodes.len();
                nodes.push(target.to_string());
                node_rank.insert(target.to_string(), idx);
                weighted.push(Vec::new());
                queue.push_back((idx, depth + 1));
                idx
            } else {
                continue;
            };
            if cur_idx != to_idx {
                weighted[cur_idx].push((to_idx, 1.0));
                weighted[to_idx].push((cur_idx, ASK_INBOUND_EDGE_WEIGHT));
            }
        }

        // Inbound deterministic Calls edges (`source -> cur_name`): weight 1.0 forward,
        // `ASK_INBOUND_EDGE_WEIGHT` reverse.
        for &id in index.into_target_symbol(&cur_name) {
            if index.kind(id) != EdgeKind::Calls
                || !index.admits(id, min_confidence)
                || !edge_in_scope(id)
            {
                continue;
            }
            let source = index.source_symbol(id);
            let from_idx = if let Some(&existing) = node_rank.get(source) {
                existing
            } else if nodes.len() < ASK_NEIGHBORHOOD_MAX_NODES {
                let idx = nodes.len();
                nodes.push(source.to_string());
                node_rank.insert(source.to_string(), idx);
                weighted.push(Vec::new());
                queue.push_back((idx, depth + 1));
                idx
            } else {
                continue;
            };
            if cur_idx != from_idx {
                weighted[from_idx].push((cur_idx, 1.0));
                weighted[cur_idx].push((from_idx, ASK_INBOUND_EDGE_WEIGHT));
            }
        }
    }

    // Deduplicate per node, keeping the maximum weight for any parallel edge.
    for neighbours in &mut weighted {
        neighbours.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.total_cmp(&a.1)));
        neighbours.dedup_by_key(|(dst, _)| *dst);
    }

    Ok((
        nodes,
        weighted,
        any_call_touched_seed,
        admitted_call_touched_seed,
    ))
}

/// Personalized PageRank over weighted adjacency lists with restart probability
/// [`ASK_RESTART`].
pub fn personalized_pagerank_weighted(
    adjacency: &[Vec<(usize, f32)>],
    personalization: &[f32],
    cancel: &Cancel,
) -> Result<Vec<f32>, QueryCancelled> {
    let n = adjacency.len();
    debug_assert_eq!(n, personalization.len());
    if n == 0 {
        return Ok(Vec::new());
    }
    let teleport_sum: f32 = personalization.iter().sum();
    if teleport_sum <= 0.0 || teleport_sum.is_nan() {
        return Ok(vec![0.0; n]);
    }
    let teleport: Vec<f32> = personalization
        .iter()
        .map(|weight| weight / teleport_sum)
        .collect();

    let out_weight_sums: Vec<f32> = adjacency
        .iter()
        .map(|outs| outs.iter().map(|(_, w)| *w).sum())
        .collect();

    let mut rank = teleport.clone();
    for step in 0..ASK_MAX_ITERS {
        cancel.check_every(step)?;
        let mut next = vec![0.0; n];
        let mut dangling = 0.0f32;
        for (i, outs) in adjacency.iter().enumerate() {
            let w_sum = out_weight_sums[i];
            if outs.is_empty() || w_sum <= 0.0 {
                dangling += rank[i];
            } else {
                let scale = rank[i] / w_sum;
                for &(j, w) in outs {
                    next[j] += scale * w;
                }
            }
        }
        for j in 0..n {
            next[j] += dangling * teleport[j];
            next[j] = ASK_RESTART * teleport[j] + (1.0 - ASK_RESTART) * next[j];
        }
        rank = next;
    }
    Ok(rank)
}

/// Personalized PageRank with restart probability [`ASK_RESTART`].
///
/// `personalization` must be non-negative and sum to a positive total over the
/// seed mass; dangling nodes redistribute according to it. Cancellation is
/// checked once per iteration.
pub fn personalized_pagerank(
    outbound: &[Vec<usize>],
    personalization: &[f32],
    cancel: &Cancel,
) -> Result<Vec<f32>, QueryCancelled> {
    let n = outbound.len();
    debug_assert_eq!(n, personalization.len());
    if n == 0 {
        return Ok(Vec::new());
    }
    let teleport_sum: f32 = personalization.iter().sum();
    if teleport_sum <= 0.0 || teleport_sum.is_nan() {
        return Ok(vec![0.0; n]);
    }
    let teleport: Vec<f32> = personalization
        .iter()
        .map(|weight| weight / teleport_sum)
        .collect();

    let mut rank = teleport.clone();
    for step in 0..ASK_MAX_ITERS {
        cancel.check_every(step)?;
        let mut next = vec![0.0; n];
        // Every dangling node hands its mass to the teleport distribution, so
        // the total is summed once and spread once. Spreading it per dangling
        // node was O(dangling × n) per iteration — on ScholarLM's ask graph,
        // tens of thousands of nodes squared, 32 times.
        let mut dangling = 0.0f32;
        for (i, outs) in outbound.iter().enumerate() {
            if outs.is_empty() {
                dangling += rank[i];
            } else {
                let share = rank[i] / outs.len() as f32;
                for &j in outs {
                    next[j] += share;
                }
            }
        }
        for j in 0..n {
            next[j] += dangling * teleport[j];
            next[j] = ASK_RESTART * teleport[j] + (1.0 - ASK_RESTART) * next[j];
        }
        rank = next;
    }
    Ok(rank)
}

/// What an `ask` walk is answering for. One value per surface, so the two
/// ways the evidence pack differs from plain `ask` travel together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AskShape {
    /// Plain `ask` (CLI `devmap ask`, MCP `devmap_ask`): hits in blended score
    /// order, each budgeted at its whole source. Tests keep their score place,
    /// because this answer has no other channel that names them.
    Hits,
    /// `ask --evidence` (MCP `devmap_ask_evidence`): implementation hits ahead
    /// of test hits ([`implementation_first`]), budgeted as the pack prints them
    /// ([`crate::evidence::fold_aware_take`]). Tests the order pushes past the
    /// budget are still named, by the pack's `related_tests`.
    Evidence,
}

impl AskShape {
    pub(crate) fn fold_aware(self) -> bool {
        self == Self::Evidence
    }
}

/// An `ask --evidence` ordering with every implementation hit ahead of every
/// test hit. Plain `ask` does not use it; see [`AskShape`].
///
/// A test is named for the behaviour it checks
/// (`TestInputsLogNeverContainsValuesEvenWhenStoredValuesOverlap`), so it
/// shares more of a plain-language question's words than the code it tests.
/// Ranked on score alone it takes the head of the page, and the budget cuts off
/// the implementation the question is about. On ten bug reports across four
/// repositories, test files took list slots ahead of the file the fix went
/// into on seven: on five that file was pushed down, and on two it was cut
/// from the page (`benchmarks/agenttokens/PREREG.md`, "Ranking fix",
/// 2026-11-29).
///
/// The answer to "where does this happen" is the code that does it. The tests
/// that check it follow, so they are what the budget cuts first, and the pack's
/// `related_tests` still names the test files that reach the implementation
/// hits. Nothing is dropped and no weight is involved: each group keeps the
/// blended score order it arrived in, because the partition is stable.
///
/// A hit is a test by the per-unit rule the evidence pack labels it with: its
/// path is a test path, or a test runner invokes it (`test_symbols`, keyed by
/// qualified name).
pub(crate) fn implementation_first(
    symbols: &[devmap_store::StoredSymbol],
    ordered: Vec<(usize, f32)>,
    test_symbols: &HashSet<String>,
) -> Vec<(usize, f32)> {
    let (mut implementation, tests): (Vec<_>, Vec<_>) =
        ordered.into_iter().partition(|&(position, _)| {
            let symbol = &symbols[position];
            !(crate::engine::is_test_path(&symbol.path)
                || test_symbols.contains(&symbol.qualified_name))
        });
    implementation.extend(tests);
    implementation
}

/// How many of the best TF-IDF matches the coverage note judges.
///
/// The first page an agent reads, not the whole tail: a weak head under a
/// strong match ranked 400th is still a weak answer.
pub const ASK_COVERAGE_HEAD: usize = 10;

/// Line carried when seeds matched lexically but every call edge touching
/// them sat below the confidence floor, so call-graph re-ranking was skipped
/// and lexical BM25 matches are returned instead.
pub fn confidence_withheld_reason() -> String {
    "call-graph re-ranking was skipped for confidence: every call edge \
     among the seeds sits below the confidence floor; returning lexical \
     BM25 matches"
        .to_string()
}

/// Honesty caveat carried when seeds matched lexically, call edges touched
/// them, and every touching call edge sat below `min_confidence`: sub-floor
/// edges stay excluded from PPR while lexical seed hits are returned.
pub fn confidence_fallback_reason() -> String {
    "call-graph re-ranking was skipped for confidence: every call edge touching \
     the seeds sits below the confidence floor; returning lexical seed ranking"
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cancel::Cancel;

    #[test]
    fn seed_text_includes_docstring_only_when_present() {
        assert_eq!(seed_text("cache", "a.py::cache", None), "cache a.py::cache");
        assert_eq!(
            seed_text("cache", "a.py::cache", Some("  stores llm replies  ")),
            "cache a.py::cache stores llm replies"
        );
        assert_eq!(
            seed_text("cache", "a.py::cache", Some("   ")),
            "cache a.py::cache"
        );
    }

    #[test]
    fn pagerank_survives_a_call_cycle() {
        // 0 → 1 → 0. Without a fixed iter cap this would not terminate under a
        // naive walk; with one it must finish and keep both nodes positive.
        let outbound = vec![vec![1], vec![0]];
        let personalization = vec![1.0, 0.0];
        let ranks = personalized_pagerank(&outbound, &personalization, &Cancel::new()).unwrap();
        assert_eq!(ranks.len(), 2);
        assert!(ranks[0] > 0.0 && ranks[1] > 0.0, "{ranks:?}");
        assert!(
            ranks[0] >= ranks[1],
            "seed should keep at least as much mass as its callee: {ranks:?}"
        );
    }

    #[test]
    fn default_floor_is_the_deterministic_rung() {
        assert!((ASK_DEFAULT_MIN_CONFIDENCE - 1.0).abs() < f32::EPSILON);
    }
}
