use super::{
    blast_layer_tokens, budget_take, edge_kind_name, stored_edge_to_resolved, BYTES_PER_TOKEN,
};
use crate::access::AccessAccounting;
use crate::cancel::Cancel;
use crate::model::{BlastLayer, BlastRadius, ResolutionAvailability, UnresolvedNamesakes};
use devmap_analyze::traversal::TraversalStop;
use devmap_resolve::model::{AccessMode, LangFamily, ResolutionKind, ResolvedEdge};
use devmap_store::GenerationEdges;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Every node a walk reached, with the file it was reached in: its starts and
/// both endpoints of every edge it measured. One rule for both engines.
pub(super) fn reached_by(
    starts: BTreeSet<(String, String)>,
    edges: &[ResolvedEdge],
) -> BTreeSet<(String, String)> {
    let mut reached = starts;
    for edge in edges {
        reached.insert((edge.source_symbol.clone(), edge.source_file.clone()));
        reached.insert((edge.target_symbol.clone(), edge.target_file.clone()));
    }
    reached
}

/// The traversed identities, mapped back to the full edges they name.
///
/// Public so `examples/query_bench.rs` can time this phase of an `impact`
/// call against the real function rather than against a copy of it that
/// could drift from it.
pub fn traversed_resolution_edges(
    traversal: &devmap_analyze::traversal::TraversalResult,
    edges: &[ResolvedEdge],
    min_confidence: f32,
) -> Vec<ResolvedEdge> {
    // Borrowed keys. The set is built from the walk, which outlives this call,
    // and probed with slices of `edges`, which the caller owns — so the scan
    // allocates nothing. The previous spelling built an owned `(String, String,
    // String)` key for *every edge in the generation* purely to ask a question
    // and then dropped it: three allocations per edge, so ~2.0M per `impact`
    // on a 660,000-edge store, measured at 42.9 ms against 11.2 ms here
    // (`examples/query_phase_ab.rs`, hypothesis H2).
    //
    // `edge_kind_name` has to spell a kind exactly as `traverse_graph` recorded
    // it — that side uses `format!("{:?}", kind)`. If the two ever diverge this
    // filter matches nothing and `impact` answers "no callers" from a
    // comparison that never ran, which is the Class A failure this codebase
    // treats as worse than a visible gap. Both directions are pinned by
    // `edge_kind_name_is_the_spelling_traverse_graph_records`.
    let traversed: std::collections::BTreeSet<(&str, &str, &str)> = traversal
        .traversed_edges
        .iter()
        .map(|edge| {
            (
                edge.source.as_str(),
                edge.target.as_str(),
                edge.edge_kind.as_str(),
            )
        })
        .collect();
    edges
        .iter()
        .filter(|edge| {
            edge.confidence.0 >= min_confidence
                && traversed.contains(&(
                    edge.source_symbol.as_str(),
                    edge.target_symbol.as_str(),
                    edge_kind_name(edge.edge_kind),
                ))
        })
        .cloned()
        .collect()
}

/// Ceiling on nodes any one walk in this engine may visit.
///
/// Named because three surfaces now share it — `impact`, `trace` and the blast
/// radius — and a second literal would let one of them cap somewhere else while
/// reporting the first number in its `walk_incomplete` sentence.
pub(super) const TRAVERSAL_MAX_NODES: usize = 5_000;

/// Token cost the budgeter charges for one graph edge, everywhere.
pub const EDGE_TOKENS: u32 = 25;
/// Token cost of one dead-symbol row, and so the divisor that turns a budget
/// into how many rows are worth reading.
pub(super) const DEAD_SYMBOL_TOKENS: u32 = 30;

/// Node ids listed per blast-radius band. The band's exact size travels in
/// `node_count` regardless, so this trims the listing, never the count.
pub(super) const BLAST_LAYER_NODE_SAMPLE: usize = 50;

/// Reached symbols listed per affected test file; `reached_symbols` stays exact.
pub(super) const AFFECTED_SYMBOL_SAMPLE: usize = 8;

/// Fixed per-definition cost in `explore`'s packer: identity, kind, span, score
/// and the two edge-response envelopes, before any source text.
pub(super) const EXPLORE_DEFINITION_OVERHEAD_TOKENS: u32 = 40;

/// The `file::symbol` identity every traversal surface resolves.
pub(crate) fn node_id_of(file_path: &str, symbol_name: &str) -> String {
    if file_path.is_empty() {
        return symbol_name.to_string();
    }
    if symbol_name.is_empty() {
        return file_path.to_string();
    }
    // A stored symbol is usually qualified already (`file::name`). Prefixing
    // it again produced `file::file::name` — an id no traversal accepts, and
    // the one the ambiguous-name refusal told agents to paste back.
    if symbol_name == file_path
        || symbol_name
            .strip_prefix(file_path)
            .is_some_and(|rest| rest.starts_with("::"))
    {
        return symbol_name.to_string();
    }
    format!("{file_path}::{symbol_name}")
}

/// The edges a walk crossed, read out of the index instead of scanned for.
///
/// Same answer as [`traversed_resolution_edges`] over the whole generation,
/// and the same *set*: every stored edge whose `(source, target, kind)` the
/// walk crossed, including duplicates in other files, at or above the caller's
/// floor. What changes is the cost — the out-edges of the symbols the walk
/// actually reached, rather than every row in the generation.
///
/// Two thresholds, deliberately, because the code this replaces applied two:
/// `admits` is the store's rounded comparison, which decides what the walk was
/// allowed to cross, and the plain `>= min_confidence` below decides what the
/// answer may contain. An edge can pass the first and fail the second, and it
/// did before, so it still must.
pub(super) fn indexed_traversed_edges(
    index: &GenerationEdges,
    traversal: &devmap_analyze::traversal::TraversalResult,
    min_confidence: f32,
    access_modes: Option<&[AccessMode]>,
    cancel: &Cancel,
) -> anyhow::Result<(Vec<ResolvedEdge>, Option<AccessAccounting>)> {
    let traversed: std::collections::BTreeSet<(&str, &str, &str)> = traversal
        .traversed_edges
        .iter()
        .map(|edge| {
            (
                edge.source.as_str(),
                edge.target.as_str(),
                edge.edge_kind.as_str(),
            )
        })
        .collect();
    let sources: std::collections::BTreeSet<&str> =
        traversed.iter().map(|(source, _, _)| *source).collect();
    let mut ids: Vec<u32> = Vec::new();
    for (checked, source) in sources.iter().enumerate() {
        cancel.check_every(checked)?;
        for id in index.from_source_symbol(source) {
            if !index.admits(*id, min_confidence) || index.confidence(*id) < min_confidence {
                continue;
            }
            if traversed.contains(&(
                index.source_symbol(*id),
                index.target_symbol(*id),
                index.kind_label(*id),
            )) {
                ids.push(*id);
            }
        }
    }
    // Ascending ids are the generation's own edge order, which is the order the
    // scan this replaces produced and the final tie-break of the sort that
    // follows (R4).
    ids.sort_unstable();
    let mut edges = Vec::with_capacity(ids.len());
    for (checked, id) in ids.into_iter().enumerate() {
        cancel.check_every(checked)?;
        edges.push(stored_edge_to_resolved(index.stored_edge(id))?);
    }
    Ok(crate::access::narrow(edges, access_modes))
}

/// Traversal starts, found through the index rather than by scanning.
///
/// For path and `file::symbol` queries this is identical to the
/// [`traversal_starts`] scan it replaced — same pairs, same order and
/// duplicates. The traversal admits distinct seeds before applying its node
/// cap, so repeated edge endpoints cannot consume that capacity. What changes
/// is the cost: a symbol query tests the distinct symbols and a path query the
/// distinct files, instead of testing every edge.
///
/// A bare **symbol** query is different. Matching more than one definition
/// (distinct `(symbol, file)` pairs) is refused rather than walked: a union of
/// every namesake's blast radius is a wrong answer to "what does this change
/// reach". The error lists candidate `file::symbol` ids so the caller can
/// disambiguate. Search and explore still return the set; they do not go
/// through this function for their result lists.
///
/// Lifted out of `traverse` so the blast radius resolves its seeds through the
/// same matcher the traversal does. Resolving them two ways is how a radius
/// ends up seeded from a symbol the trace never visits.
/// What a ledger read for `impact` came back with.
pub(super) enum NamesakeRead {
    /// The target names no callee (a file or blank query).
    NotApplicable,
    /// The walk's generation is no longer retained, so no consistent read.
    GenerationGone,
    Read(UnresolvedNamesakes),
}

/// The name a call site would record for a symbol: the last segment of a
/// qualified name, past `::` and past `.` (stripping any Objective-C `-`/`+`
/// polarity prefix). `a/job.go::YoloJob.record`, `YoloJob.record`, and
/// `o/T.m::T.-record` all call `record`. `None` for an empty tail.
pub(super) fn bare_callee_name(symbol: &str) -> Option<&str> {
    let tail = symbol.rsplit("::").next().unwrap_or(symbol);
    let tail = tail
        .rsplit('.')
        .next()
        .unwrap_or(tail)
        .trim()
        .trim_start_matches(['-', '+']);
    (!tail.is_empty()).then_some(tail)
}

/// The resolution family a repository path belongs to, by its language.
pub(super) fn family_of_path(path: &str) -> LangFamily {
    LangFamily::from_lang(devmap_extract::languages::detect_language(Path::new(path)))
}

pub(super) fn indexed_traversal_starts(
    index: &GenerationEdges,
    target: &str,
    reverse: bool,
    min_confidence: f32,
    cancel: &Cancel,
) -> anyhow::Result<Vec<(String, String)>> {
    let query = crate::query_match::classify(target);
    let mut ids: Vec<u32> = Vec::new();
    let mut symbol_fallback = false;
    match query {
        crate::query_match::StartQuery::Nothing => {}
        crate::query_match::StartQuery::Qualified { symbol, .. } => {
            let trimmed = target.trim();
            let mut matched_by_file_or_module = false;
            for (checked, (candidate, group)) in index.symbols(reverse).enumerate() {
                cancel.check_every(checked)?;
                if !crate::query_match::symbol_matches(candidate, symbol) {
                    continue;
                }
                for id in group {
                    let path = if reverse {
                        index.target_file(*id)
                    } else {
                        index.source_file(*id)
                    };
                    if crate::query_match::qualified_file_or_module_matches(
                        trimmed, candidate, path,
                    ) {
                        matched_by_file_or_module = true;
                        ids.push(*id);
                    } else if crate::query_match::scoped_symbol_matches(candidate, trimmed) {
                        ids.push(*id);
                    }
                }
            }
            // A pure `Type::method` match (no file or module qualifier matched)
            // behaves like `Type.method`: refuse when it names multiple files.
            if !ids.is_empty() && !matched_by_file_or_module {
                symbol_fallback = true;
            }
        }
        crate::query_match::StartQuery::Path(path) => {
            for (checked, (candidate, group)) in index.files(reverse).enumerate() {
                cancel.check_every(checked)?;
                if crate::query_match::path_matches(candidate, path) {
                    ids.extend_from_slice(group);
                }
            }
            // `Thing.go` ends in a source extension, so it reads as a path — but
            // no file by that name is indexed, and a symbol is: the method `go`
            // of `Thing`. A dotted name with no separator that names no file is
            // asked of the symbols before the answer is "no start".
            if ids.is_empty() && !path.contains(['/', '\\']) {
                for (checked, (candidate, group)) in index.symbols(reverse).enumerate() {
                    cancel.check_every(checked)?;
                    if crate::query_match::symbol_matches(candidate, path) {
                        ids.extend_from_slice(group);
                    }
                }
                symbol_fallback = true;
            }
        }
        crate::query_match::StartQuery::Symbol(name) => {
            for (checked, (candidate, group)) in index.symbols(reverse).enumerate() {
                cancel.check_every(checked)?;
                if crate::query_match::symbol_matches(candidate, name) {
                    ids.extend_from_slice(group);
                }
            }
            // A name that is no symbol may be a component: `MarkdownBody` is
            // `MarkdownBody.svelte`, which the graph holds as a file node. Only
            // when no symbol answers to the name, so a real symbol is never
            // shadowed, and through the same ambiguity refusal below.
            if ids.is_empty() {
                for (checked, (candidate, group)) in index.symbols(reverse).enumerate() {
                    cancel.check_every(checked)?;
                    if crate::query_match::component_file_matches(candidate, name) {
                        ids.extend_from_slice(group);
                    }
                }
            }
        }
    }
    ids.retain(|id| index.admits(*id, min_confidence));
    ids.sort_unstable();
    let starts: Vec<(String, String)> = ids
        .into_iter()
        .map(|id| {
            if reverse {
                (
                    index.target_symbol(id).to_string(),
                    index.target_file(id).to_string(),
                )
            } else {
                (
                    index.source_symbol(id).to_string(),
                    index.source_file(id).to_string(),
                )
            }
        })
        .collect();
    // Bare names only. A file seed expanding to every member, or a qualified
    // `file::symbol`, is a deliberate scope — unioning those is correct.
    if symbol_fallback || matches!(query, crate::query_match::StartQuery::Symbol(_)) {
        refuse_ambiguous(target, &starts)?;
    }
    Ok(starts)
}

/// What an answer says about a component its bare name did not reach.
///
/// A component is its file, found by its stem only when no symbol answers to
/// the name. Two silences follow, and this names both: the symbol won and a
/// component of the same stem exists (`impact Real` is `Real.ts::Real`), and
/// nothing matched but a component differs from the name only in case.
/// `None` for a path, a qualified name or a name that needs neither.
pub(super) fn component_note(
    index: &GenerationEdges,
    target: &str,
    reverse: bool,
    cancel: &Cancel,
) -> anyhow::Result<Option<String>> {
    let crate::query_match::StartQuery::Symbol(name) = crate::query_match::classify(target) else {
        return Ok(None);
    };
    let mut symbol_hit = false;
    let mut exact: BTreeSet<&str> = BTreeSet::new();
    let mut folded: BTreeSet<&str> = BTreeSet::new();
    for (checked, (candidate, _)) in index.symbols(reverse).enumerate() {
        cancel.check_every(checked)?;
        if crate::query_match::symbol_matches(candidate, name) {
            symbol_hit = true;
        }
        if let Some(stem) = crate::query_match::component_stem(candidate) {
            if stem == name {
                exact.insert(candidate);
            } else if stem.eq_ignore_ascii_case(name) {
                folded.insert(candidate);
            }
        }
    }
    let list = |paths: &BTreeSet<&str>| paths.iter().copied().collect::<Vec<_>>().join(", ");
    Ok(if symbol_hit && !exact.is_empty() {
        Some(format!(
            "`{name}` was answered as a symbol; a component of that name also exists ({}) and \
             was passed over, ask for it by its path",
            list(&exact)
        ))
    } else if !symbol_hit && exact.is_empty() && !folded.is_empty() {
        Some(format!(
            "no symbol or component is named `{name}`; a component differs only in case: {}",
            list(&folded)
        ))
    } else {
        None
    })
}

/// The one rule for a bare name that resolves to several symbols: refuse and
/// list the candidates. Shared so the store-backed and in-memory engines, and
/// every verb, cannot disagree about when a name is ambiguous.
pub(super) fn refuse_ambiguous(target: &str, starts: &[(String, String)]) -> anyhow::Result<()> {
    // Dedup by the id the candidates print, not by the raw (symbol, file)
    // pair: a bare `foo` and an already-qualified `a.rs::foo` in the same file
    // are one node, and listing it twice was a false refusal.
    let unique: BTreeSet<String> = starts
        .iter()
        .map(|(symbol, file)| node_id_of(file, symbol))
        .collect();
    if unique.len() > 1 {
        let total = unique.len();
        let cap = crate::params::MAX_LISTED_ALTERNATIVES;
        let mut shown: Vec<String> = unique.into_iter().take(cap).collect();
        if total > shown.len() {
            shown.push(format!("… and {} more", total - cap));
        }
        anyhow::bail!(
            "ambiguous symbol '{target}'; use an exact ID or file::symbol; candidates: {}",
            shown.join(", ")
        );
    }
    Ok(())
}

pub fn traversal_starts(
    edges: &[ResolvedEdge],
    target: &str,
    reverse: bool,
) -> Vec<(String, String)> {
    edges
        .iter()
        .filter(|edge| {
            if reverse {
                crate::query_match::traversal_start_matches(
                    target,
                    &edge.target_symbol,
                    &edge.target_file,
                )
            } else {
                crate::query_match::traversal_start_matches(
                    target,
                    &edge.source_symbol,
                    &edge.source_file,
                )
            }
        })
        .map(|edge| {
            if reverse {
                (edge.target_symbol.clone(), edge.target_file.clone())
            } else {
                (edge.source_symbol.clone(), edge.source_file.clone())
            }
        })
        .collect()
}

pub(super) const MAX_NEAR_MATCH_CANDIDATES: usize = 3;

/// Bounded Levenshtein edit distance between two short strings.
///
/// Returns `None` if the true edit distance exceeds `max_dist` or if either
/// string is longer than 64 chars (keeping near-match scans strictly O(N)).
pub(crate) fn bounded_levenshtein(a: &str, b: &str, max_dist: usize) -> Option<usize> {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    if a_chars.len() > 64 || b_chars.len() > 64 {
        return None;
    }
    if a_chars.len().abs_diff(b_chars.len()) > max_dist {
        return None;
    }
    let mut prev: Vec<usize> = (0..=b_chars.len()).collect();
    let mut curr = vec![0usize; b_chars.len() + 1];
    for (i, &ca) in a_chars.iter().enumerate() {
        curr[0] = i + 1;
        let mut row_min = curr[0];
        for (j, &cb) in b_chars.iter().enumerate() {
            let cost = usize::from(ca != cb);
            let val = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
            curr[j + 1] = val;
            row_min = row_min.min(val);
        }
        if row_min > max_dist {
            return None;
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    let dist = prev[b_chars.len()];
    (dist <= max_dist).then_some(dist)
}

fn split_candidate_needle(target: &str) -> (Option<String>, String) {
    let trimmed = target.trim();
    match trimmed.rsplit_once("::") {
        Some((prefix, sym)) if !sym.trim().is_empty() => (
            Some(prefix.trim().to_lowercase()),
            sym.trim().to_lowercase(),
        ),
        _ => (None, trimmed.to_lowercase()),
    }
}

fn score_symbol_name(candidate: &str, sym_needle: &str) -> u32 {
    if sym_needle.is_empty() || candidate.is_empty() {
        return 0;
    }
    let sym_lower = candidate.to_lowercase();
    let tail_lower = sym_lower
        .rsplit("::")
        .next()
        .unwrap_or(&sym_lower)
        .rsplit('.')
        .next()
        .unwrap_or(&sym_lower);
    if sym_lower == sym_needle || tail_lower == sym_needle {
        return 1000;
    }
    let needle_chars = sym_needle.chars().count();
    let tail_chars = tail_lower.chars().count();
    let len_penalty = u32::try_from(tail_chars.abs_diff(needle_chars).min(50)).unwrap_or(50);
    if sym_lower.starts_with(sym_needle)
        || tail_lower.starts_with(sym_needle)
        || (tail_chars >= 3 && sym_needle.starts_with(tail_lower))
    {
        return 800u32.saturating_sub(len_penalty);
    }
    if (needle_chars >= 3 && (sym_lower.contains(sym_needle) || tail_lower.contains(sym_needle)))
        || (tail_chars >= 3 && sym_needle.contains(tail_lower))
    {
        return 600u32.saturating_sub(len_penalty);
    }
    if needle_chars >= 3 {
        let max_dist = (needle_chars / 3).clamp(1, 3);
        let dist = bounded_levenshtein(tail_lower, sym_needle, max_dist)
            .or_else(|| bounded_levenshtein(&sym_lower, sym_needle, max_dist));
        if let Some(d) = dist {
            return match d {
                1 => 500u32.saturating_sub(len_penalty),
                2 => 350u32.saturating_sub(len_penalty),
                _ => 200u32.saturating_sub(len_penalty),
            };
        }
    }
    0
}

fn file_hint_bonus(file: &str, file_hint: Option<&str>) -> u32 {
    let Some(hint) = file_hint else {
        return 0;
    };
    if hint.is_empty() {
        return 0;
    }
    let file_lower = file.to_lowercase();
    if file_lower == hint || file_lower.ends_with(hint) || file_lower.contains(hint) {
        100
    } else {
        0
    }
}

fn top_scored_candidates(scores: std::collections::BTreeMap<String, u32>) -> Vec<String> {
    let mut ranked: Vec<(u32, String)> =
        scores.into_iter().map(|(id, score)| (score, id)).collect();
    ranked.sort_by(|(sa, ia), (sb, ib)| sb.cmp(sa).then_with(|| ia.cmp(ib)));
    ranked
        .into_iter()
        .take(MAX_NEAR_MATCH_CANDIDATES)
        .map(|(_, id)| id)
        .collect()
}

/// Up to three close `file::symbol` names from the in-memory edge index,
/// bounded to distinct symbols already in memory and checking cancellation.
pub(super) fn near_indexed_symbol_candidates(
    index: &GenerationEdges,
    target: &str,
    cancel: &Cancel,
) -> anyhow::Result<Vec<String>> {
    let (file_hint, sym_needle) = split_candidate_needle(target);
    if sym_needle.is_empty() {
        return Ok(Vec::new());
    }
    let mut scores: std::collections::BTreeMap<String, u32> = std::collections::BTreeMap::new();
    let mut checked = 0usize;
    for reverse in [false, true] {
        for (symbol, group) in index.symbols(reverse) {
            cancel.check_every(checked)?;
            checked += 1;
            let base = score_symbol_name(symbol, &sym_needle);
            if base == 0 {
                continue;
            }
            let mut seen_files: BTreeSet<&str> = BTreeSet::new();
            for &id in group {
                let file = if reverse {
                    index.target_file(id)
                } else {
                    index.source_file(id)
                };
                if seen_files.insert(file) {
                    let score = base + file_hint_bonus(file, file_hint.as_deref());
                    let node_id = node_id_of(file, symbol);
                    scores
                        .entry(node_id)
                        .and_modify(|s| *s = (*s).max(score))
                        .or_insert(score);
                }
            }
        }
    }
    Ok(top_scored_candidates(scores))
}

/// Up to three close `file::symbol` names from an in-memory edge slice,
/// matching [`near_indexed_symbol_candidates`] for store/in-memory parity.
pub(super) fn near_edge_symbol_candidates(edges: &[ResolvedEdge], target: &str) -> Vec<String> {
    let (file_hint, sym_needle) = split_candidate_needle(target);
    if sym_needle.is_empty() {
        return Vec::new();
    }
    let mut scores: std::collections::BTreeMap<String, u32> = std::collections::BTreeMap::new();
    for edge in edges {
        for (symbol, file) in [
            (edge.source_symbol.as_str(), edge.source_file.as_str()),
            (edge.target_symbol.as_str(), edge.target_file.as_str()),
        ] {
            let base = score_symbol_name(symbol, &sym_needle);
            if base == 0 {
                continue;
            }
            let score = base + file_hint_bonus(file, file_hint.as_deref());
            let node_id = node_id_of(file, symbol);
            scores
                .entry(node_id)
                .and_modify(|s| *s = (*s).max(score))
                .or_insert(score);
        }
    }
    top_scored_candidates(scores)
}

/// Plain-language miss reason for a symbol lookup on a built index.
pub(super) fn symbol_not_indexed_reason(target: &str, candidates: &[String]) -> String {
    if candidates.is_empty() {
        format!("{target} is not indexed. Try devmap_search to find matching symbols.")
    } else {
        format!(
            "{target} is not indexed. Close matches: {}. Try devmap_search to find matching symbols.",
            candidates.join(", ")
        )
    }
}

/// One distance band of a [`BlastWalk`], before sampling or budgeting.
///
/// `members` pairs each reached symbol with the file the reaching edge named,
/// so a derived answer never has to guess which file a qualified name lives in.
pub(super) struct BlastBand {
    pub(super) depth: usize,
    pub(super) members: BTreeSet<(String, String)>,
    pub(super) node_confidences: BTreeMap<String, f32>,
    pub(super) lowest_confidence: Option<f32>,
    pub(super) node_count: u32,
}

/// The complete result of an inbound walk: every band, unsampled, unbudgeted.
///
/// Separated from [`BlastRadius`] because two consumers want different things
/// from it. `affected_tests` needs everything the walk reached — deriving its
/// answer from a trimmed list would drop tests without any counter saying so.
/// `explore` needs something that fits a token budget. Presentation is
/// [`Self::into_radius`]; derivation reads the bands directly.
pub(super) struct BlastWalk {
    pub(super) seeds: Vec<(String, String)>,
    pub(super) unmatched: Vec<String>,
    pub(super) bands: Vec<BlastBand>,
    pub(super) total_impacted: u32,
    pub(super) stop: TraversalStop,
    pub(super) depth_cap: usize,
    /// True when no target resolved to a traversal start at all — an answer of
    /// "nothing is impacted" that nothing actually looked for.
    pub(super) unresolved_seeds: bool,
    pub(super) coverage_gap: Option<String>,
}

/// Reason attached to `ResolutionAvailability::Unavailable` when no target
/// resolved to an indexed traversal start.
pub(super) const NO_TARGET_MATCHED_REASON: &str = "no target matched an indexed traversal start";

impl BlastWalk {
    /// Why the walk is a lower bound, or `None` when it ran to completion.
    pub(super) fn incomplete_reason(&self) -> Option<String> {
        let unmatched = (!self.unresolved_seeds && !self.unmatched.is_empty()).then(|| {
            format!(
                "{} target(s) matched no indexed traversal start and were skipped",
                self.unmatched.len()
            )
        });
        devmap_analyze::combine_reasons(
            devmap_analyze::combine_reasons(
                self.stop.reason(self.depth_cap, TRAVERSAL_MAX_NODES),
                unmatched,
            ),
            self.coverage_gap.clone(),
        )
    }

    /// Sample each band and pack the bands into `token_budget`.
    ///
    /// The two trims are reported separately and neither touches a count:
    /// `nodes_omitted` per band, `hidden`/`truncated` for the band list.
    pub(super) fn into_radius(self, token_budget: u32) -> BlastRadius {
        let incomplete = self.incomplete_reason();
        let layers: Vec<BlastLayer> = self
            .bands
            .into_iter()
            .map(|band| {
                let nodes: Vec<String> = band
                    .members
                    .iter()
                    .take(BLAST_LAYER_NODE_SAMPLE)
                    .map(|(symbol, _)| symbol.clone())
                    .collect();
                let node_confidences: BTreeMap<String, f32> = nodes
                    .iter()
                    .filter_map(|sym| {
                        band.node_confidences
                            .get(sym)
                            .copied()
                            .map(|c| (sym.clone(), c))
                    })
                    .collect();
                BlastLayer {
                    depth: band.depth,
                    nodes_omitted: band
                        .node_count
                        .saturating_sub(u32::try_from(nodes.len()).unwrap_or(u32::MAX)),
                    nodes,
                    node_count: band.node_count,
                    lowest_confidence: band.lowest_confidence,
                    node_confidences,
                    direct: Vec::new(),
                    dispatch: Vec::new(),
                }
            })
            .collect();
        let seeds = self.seeds.into_iter().map(|(symbol, _)| symbol).collect();
        let mut radius = pack_radius(
            seeds,
            self.unmatched,
            layers,
            self.total_impacted,
            token_budget,
        );
        if self.unresolved_seeds {
            radius.layers.resolution = ResolutionAvailability::Unavailable {
                reason: NO_TARGET_MATCHED_REASON.to_string(),
            };
        }
        radius.layers.walk_incomplete = incomplete;
        radius
    }
}

/// Seed ids a blast radius lists. The exact count travels in
/// [`BlastRadius::seeds_total`]; this bounds the listing, never the count.
pub(super) const BLAST_SEED_SAMPLE: usize = 10;

/// Share of a radius's budget its seed list may take: a quarter, so the bands
/// keep most of what they were given.
const BLAST_SEED_BUDGET_SHARE: u32 = 4;

/// Token cost of one listed seed id: its bytes over [`BYTES_PER_TOKEN`] plus one
/// for the separator, the rate [`blast_layer_tokens`] charges a band's nodes.
fn seed_tokens(seed: &str) -> u32 {
    u32::try_from(seed.len() / BYTES_PER_TOKEN as usize)
        .unwrap_or(u32::MAX)
        .saturating_add(1)
}

/// Shrink each band's `nodes` to what the budget left it, in order.
///
/// [`budget_take`] withholds the first band that does not fit and every band
/// after it, and a band's cost is almost entirely its listed nodes, so a budget
/// one node short of the 50-node sample showed no bands at all: the nearest
/// callers, the most useful band, were the ones dropped. A band is trimmed
/// instead, and the nodes it no longer lists are added to `nodes_omitted` —
/// `node_count` is untouched. A band whose header alone does not fit is left as
/// it is for [`budget_take`] to withhold, and so is every band after it.
fn fit_bands(layers: &mut [BlastLayer], token_budget: u32) {
    let mut remaining = token_budget;
    for layer in layers {
        let before = layer.nodes.len();
        while blast_layer_tokens(layer) > remaining && !layer.nodes.is_empty() {
            layer.nodes.pop();
        }
        if blast_layer_tokens(layer) > remaining {
            return;
        }
        let dropped = before - layer.nodes.len();
        if dropped > 0 {
            let kept: BTreeSet<&str> = layer.nodes.iter().map(String::as_str).collect();
            layer.direct.retain(|node| kept.contains(node.as_str()));
            layer.dispatch.retain(|node| kept.contains(node.as_str()));
            layer.nodes_omitted = layer
                .nodes_omitted
                .saturating_add(u32::try_from(dropped).unwrap_or(u32::MAX));
        }
        remaining -= blast_layer_tokens(layer);
    }
}

/// A radius in the form it is presented: a sampled seed list, bands trimmed to
/// fit, and both charged to `token_budget`.
///
/// The one place a radius is packed, for the walk-based producer
/// ([`BlastWalk::into_radius`]) and the edge-based one
/// ([`blast_radius_from_edges`]), so the two cannot disagree about what a
/// budget buys. The seed list is listed first at its capped cost and the bands
/// get what is left, so seeds plus bands never exceed `token_budget`.
fn pack_radius(
    seeds: Vec<String>,
    unmatched_targets: Vec<String>,
    mut layers: Vec<BlastLayer>,
    total_impacted: u32,
    token_budget: u32,
) -> BlastRadius {
    let seeds_total = u32::try_from(seeds.len()).unwrap_or(u32::MAX);
    let share = token_budget / BLAST_SEED_BUDGET_SHARE;
    let mut spent = 0u32;
    let listed: Vec<String> = seeds
        .into_iter()
        .take(BLAST_SEED_SAMPLE)
        .take_while(|seed| {
            let cost = seed_tokens(seed);
            let fits = cost <= share.saturating_sub(spent);
            if fits {
                spent += cost;
            }
            fits
        })
        .collect();
    let band_budget = token_budget.saturating_sub(spent);
    fit_bands(&mut layers, band_budget);
    BlastRadius {
        seeds_omitted: seeds_total.saturating_sub(u32::try_from(listed.len()).unwrap_or(u32::MAX)),
        seeds: listed,
        seeds_total,
        unmatched_targets,
        layers: budget_take(layers, band_budget, blast_layer_tokens),
        total_impacted,
    }
}

/// Band the endpoints of one traversal's edges by the hop that reached them.
///
/// The distance a traversal found a node at is not recoverable from an edge
/// list — an edge carries two endpoints and no hop count — which is why every
/// consumer that wanted bands had to guess, and why the guess in
/// `graph_cmd.py` labelled a three-hop dependent `depth: 1`. This recovers it
/// the only way it can be recovered honestly: by re-deriving shortest distance
/// over the edges the walk actually crossed.
///
/// **It is a partition of `edges`, not a second walk.** Everything it can name
/// is an endpoint of an edge already in this answer, so the bands and the edge
/// list cannot describe different graphs, cannot apply different direction
/// rules, and cannot come from different generations. That is the property
/// [`StoreQueryEngine::blast_walk`] cannot offer here: it walks the index
/// directly, without the traversal's reverse-direction exclusions, so it names
/// the *file* that contains the seed and everything importing it.
///
/// Breadth-first over the crossed edges reproduces the walk's own depths
/// exactly, because the walk is itself breadth-first and records the edge that
/// first reached each node — the one exception being a walk that hit the
/// recorded-edge cap, which is what `walk_incomplete` is carrying when it says
/// so.
pub(super) fn blast_radius_from_edges(
    seeds: &[String],
    edges: &[ResolvedEdge],
    reverse: bool,
    depth_cap: usize,
    token_budget: u32,
    walk_incomplete: Option<String>,
) -> BlastRadius {
    // Borrowed keys and a B-tree for the same reasons `AdjacencyIndex` uses
    // them: the edges outlive this call, and a deterministic iteration order is
    // what makes the sampled `nodes` list reproducible.
    // `(next, confidence, reached by a Dispatch edge)`.
    let mut adjacency: BTreeMap<&str, Vec<(&str, f32, bool)>> = BTreeMap::new();
    for edge in edges {
        let (from, to) = if reverse {
            (edge.target_symbol.as_str(), edge.source_symbol.as_str())
        } else {
            (edge.source_symbol.as_str(), edge.target_symbol.as_str())
        };
        let dispatch = edge
            .evidence
            .as_ref()
            .is_some_and(|evidence| evidence.kind == ResolutionKind::Dispatch);
        adjacency
            .entry(from)
            .or_default()
            .push((to, edge.confidence.0, dispatch));
    }

    let seed_set: BTreeSet<&str> = seeds.iter().map(String::as_str).collect();
    let mut visited: BTreeSet<&str> = seed_set.clone();
    let mut frontier: Vec<&str> = seed_set.iter().copied().collect();
    // `(symbol, reached by a non-dispatch edge, reached by a dispatch edge)`.
    // `(depth, members, weakest confidence on the edges that reached them)`.
    type Band<'a> = (usize, BTreeMap<&'a str, (bool, bool)>, Option<f32>);
    let mut bands: Vec<Band<'_>> = Vec::new();
    let mut total_impacted: u32 = 0;

    for depth in 1..=depth_cap {
        let mut members: BTreeMap<&str, (bool, bool)> = BTreeMap::new();
        let mut lowest: Option<f32> = None;
        for node in &frontier {
            for (next, confidence, dispatch) in
                adjacency.get(node).map(Vec::as_slice).unwrap_or_default()
            {
                if visited.contains(next) {
                    continue;
                }
                let reached = members.entry(next).or_insert((false, false));
                if *dispatch {
                    reached.1 = true;
                } else {
                    reached.0 = true;
                }
                // The weakest edge that reached anything in this band. A radius
                // held together by name-only attribution must not read like one
                // built from resolved calls.
                lowest = Some(match lowest {
                    Some(current) => current.min(*confidence),
                    None => *confidence,
                });
            }
        }
        if members.is_empty() {
            break;
        }
        let node_count = u32::try_from(members.len()).unwrap_or(u32::MAX);
        total_impacted = total_impacted.saturating_add(node_count);
        visited.extend(members.keys().copied());
        frontier = members.keys().copied().collect();
        bands.push((depth, members, lowest));
    }

    // A radius with no dispatch edge keeps both lists empty, so its JSON
    // omits the keys. Depth is the hop, not the kind of evidence.
    let separates = bands
        .iter()
        .any(|(_, members, _)| members.values().any(|(_, dispatch)| *dispatch));
    let layers: Vec<BlastLayer> = bands
        .into_iter()
        .map(|(depth, members, lowest)| {
            let node_count = u32::try_from(members.len()).unwrap_or(u32::MAX);
            let sampled: Vec<_> = members.iter().take(BLAST_LAYER_NODE_SAMPLE).collect();
            let nodes: Vec<String> = sampled
                .iter()
                .map(|(symbol, _)| (*symbol).to_string())
                .collect();
            let (direct, dispatch) = if separates {
                (
                    sampled
                        .iter()
                        .filter(|(_, (direct, _))| *direct)
                        .map(|(symbol, _)| (*symbol).to_string())
                        .collect(),
                    sampled
                        .iter()
                        .filter(|(_, (_, dispatch))| *dispatch)
                        .map(|(symbol, _)| (*symbol).to_string())
                        .collect(),
                )
            } else {
                (Vec::new(), Vec::new())
            };
            BlastLayer {
                depth,
                nodes_omitted: node_count
                    .saturating_sub(u32::try_from(nodes.len()).unwrap_or(u32::MAX)),
                nodes,
                node_count,
                lowest_confidence: lowest,
                node_confidences: BTreeMap::new(),
                direct,
                dispatch,
            }
        })
        .collect();

    // Every seed here came from `indexed_traversal_starts` and therefore
    // matched. The unmatched case never reaches this function — it returns an
    // `Unavailable` radius one level up, where the caller's own text is still
    // in hand to name.
    let mut radius = pack_radius(
        seed_set.into_iter().map(str::to_string).collect(),
        Vec::new(),
        layers,
        total_impacted,
        token_budget,
    );
    radius.layers.walk_incomplete = walk_incomplete;
    radius
}

#[cfg(test)]
mod tests {
    use super::blast_radius_from_edges;
    use devmap_extract::model::EdgeKind;
    use devmap_resolve::model::{Resolution, ResolvedEdge};
    use std::sync::Arc;

    fn edge(caller: &str, callee: &str, resolution: Resolution) -> ResolvedEdge {
        ResolvedEdge::resolved(
            caller.to_string(),
            callee.to_string(),
            caller.to_string(),
            callee.to_string(),
            EdgeKind::Calls,
            Arc::new(resolution),
            None,
        )
    }

    fn direct(caller: &str, callee: &str) -> ResolvedEdge {
        edge(
            caller,
            callee,
            Resolution::ReceiverType {
                target_symbol: callee.to_string(),
                target_file: callee.to_string(),
                receiver_type: "T".to_string(),
            },
        )
    }

    fn dispatch(caller: &str, callee: &str) -> ResolvedEdge {
        edge(
            caller,
            callee,
            Resolution::Dispatch {
                candidates: Arc::from([("impl".to_string(), "Impl.m".to_string())]),
                via_file: "iface".to_string(),
                via_symbol: "Iface.m".to_string(),
            },
        )
    }

    /// `impact --layers` keeps hop depth and names which callers are dispatch.
    #[test]
    fn layers_separate_direct_callers_from_dispatch_callers() {
        let radius = blast_radius_from_edges(
            &["seed".to_string()],
            &[
                direct("direct_caller", "seed"),
                dispatch("dispatch_caller", "seed"),
            ],
            true,
            4,
            10_000,
            None,
        );
        assert_eq!(radius.layers.items.len(), 1);
        let layer = &radius.layers.items[0];
        assert_eq!(layer.depth, 1);
        assert_eq!(layer.direct, vec!["direct_caller".to_string()]);
        assert_eq!(layer.dispatch, vec!["dispatch_caller".to_string()]);
    }

    /// A radius with no dispatch edge omits both keys.
    #[test]
    fn a_direct_only_radius_omits_the_dispatch_fields() {
        let radius = blast_radius_from_edges(
            &["seed".to_string()],
            &[direct("direct_caller", "seed")],
            true,
            4,
            10_000,
            None,
        );
        let layer = &radius.layers.items[0];
        assert!(layer.direct.is_empty());
        assert!(layer.dispatch.is_empty());
        assert_eq!(layer.depth, 1);
        let json = serde_json::to_value(layer).expect("layer serializes");
        assert!(json.get("direct").is_none());
        assert!(json.get("dispatch").is_none());
    }

    #[test]
    fn refuse_ambiguous_dedups_by_node_id_not_by_raw_pair() {
        use super::refuse_ambiguous;
        // The same definition reached once bare and once already qualified is
        // one node, not an ambiguity.
        let same_node = vec![
            ("foo".to_string(), "a.rs".to_string()),
            ("a.rs::foo".to_string(), "a.rs".to_string()),
        ];
        assert!(refuse_ambiguous("foo", &same_node).is_ok());

        // Two genuinely distinct ids are still refused, and the candidates
        // name each id once.
        let distinct = vec![
            ("foo".to_string(), "a.rs".to_string()),
            ("foo".to_string(), "b.rs".to_string()),
        ];
        let error = refuse_ambiguous("foo", &distinct)
            .expect_err("two distinct ids must be refused")
            .to_string();
        assert!(error.contains("a.rs::foo, b.rs::foo"), "{error}");
    }

    #[test]
    fn refuse_ambiguous_caps_candidates_at_max_listed_alternatives() {
        use super::refuse_ambiguous;
        let starts: Vec<(String, String)> = (0..25)
            .map(|i| ("run".to_string(), format!("src/f{i:02}.rs")))
            .collect();
        let error = refuse_ambiguous("run", &starts)
            .expect_err("25 distinct ids must be refused")
            .to_string();
        assert!(error.contains("file::symbol"), "{error}");
        assert!(error.contains("… and 5 more"), "{error}");
        let listed = error.split("candidates: ").nth(1).expect("candidates list");
        let entries: Vec<&str> = listed.split(", ").collect();
        assert_eq!(
            entries.len(),
            crate::params::MAX_LISTED_ALTERNATIVES + 1,
            "{error}"
        );
        assert!(error.contains("src/f00.rs::run"), "{error}");
        assert!(error.contains("src/f19.rs::run"), "{error}");
        assert!(!error.contains("src/f20.rs::run"), "{error}");
    }
}
