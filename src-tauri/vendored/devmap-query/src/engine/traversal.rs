use super::{
    blast_layer_tokens, budget_take, edge_kind_name, stored_edge_to_resolved, BYTES_PER_TOKEN,
};
use crate::access::AccessAccounting;
use crate::cancel::Cancel;
use crate::model::{
    BlastBandCursor, BlastLayer, BlastRadius, ResolutionAvailability, UnresolvedNamesakes,
};
use devmap_analyze::traversal::TraversalStop;
use devmap_resolve::model::{AccessMode, LangFamily, ResolutionKind, ResolvedEdge};
use devmap_store::GenerationEdges;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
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

/// Sort traversed edges by shortest hop depth from the traversal starts,
/// breaking ties by `(confidence DESC, source_file ASC, target_file ASC, source_symbol ASC)`.
///
/// For reverse (`impact`) walks, an edge's hop depth is one past the shortest
/// distance to its `target_symbol` (so direct callers of a depth-0 seed sit at
/// hop 1). For forward (`trace`) walks, it is one past the shortest distance to
/// its `source_symbol` (so direct callees of a depth-0 seed sit at hop 1).
pub(super) fn sort_traversed_edges_by_hop_depth(
    edges: &mut [ResolvedEdge],
    node_depths: &BTreeMap<String, usize>,
    reverse: bool,
) {
    let hop_depth = |edge: &ResolvedEdge| -> usize {
        let from = if reverse {
            edge.target_symbol.as_str()
        } else {
            edge.source_symbol.as_str()
        };
        node_depths
            .get(from)
            .map_or(usize::MAX, |depth| depth.saturating_add(1))
    };
    edges.sort_by(|a, b| {
        hop_depth(a)
            .cmp(&hop_depth(b))
            .then_with(|| b.confidence.0.total_cmp(&a.confidence.0))
            .then_with(|| a.source_file.cmp(&b.source_file))
            .then_with(|| a.target_file.cmp(&b.target_file))
            .then_with(|| a.source_symbol.cmp(&b.source_symbol))
    });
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
    let (starts, check_ambiguity) =
        indexed_traversal_starts_inner(index, target, reverse, min_confidence, cancel)?;
    if check_ambiguity {
        refuse_ambiguous(target, &starts)?;
    }
    Ok(starts)
}

/// Validate one `trace_between` endpoint across both outbound and inbound edge
/// tables using the exact same bare-name disambiguation rule as `impact`,
/// single-target `trace`, `neighbors`, and `affected_tests`.
pub(super) fn refuse_ambiguous_endpoint(
    index: &GenerationEdges,
    target: &str,
    min_confidence: f32,
    cancel: &Cancel,
) -> anyhow::Result<()> {
    let (mut starts, check_out) =
        indexed_traversal_starts_inner(index, target, false, min_confidence, cancel)?;
    let (in_starts, check_in) =
        indexed_traversal_starts_inner(index, target, true, min_confidence, cancel)?;
    if check_out || check_in {
        starts.extend(in_starts);
        refuse_ambiguous(target, &starts)?;
    }
    Ok(())
}

fn indexed_traversal_starts_inner(
    index: &GenerationEdges,
    target: &str,
    reverse: bool,
    min_confidence: f32,
    cancel: &Cancel,
) -> anyhow::Result<(Vec<(String, String)>, bool)> {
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
    let check_ambiguity =
        symbol_fallback || matches!(query, crate::query_match::StartQuery::Symbol(_));
    Ok((starts, check_ambiguity))
}

/// Resolves traversal starts for a batch of targets against `index` in a single
/// pass over `index.symbols(reverse)` for all `StartQuery::Qualified` targets,
/// falling back to [`indexed_traversal_starts`] for any non-qualified target.
///
/// Mathematically identical to calling [`indexed_traversal_starts`] for each
/// target in order, while avoiding `O(targets * |symbols|)` linear scans when
/// `explore` fans out across up to 20 definitions or `blast_walk` seeds from
/// many targets.
pub(super) fn indexed_traversal_starts_batch(
    index: &GenerationEdges,
    targets: &[&str],
    reverse: bool,
    min_confidence: f32,
    cancel: &Cancel,
) -> anyhow::Result<Vec<Vec<(String, String)>>> {
    if targets.is_empty() {
        return Ok(Vec::new());
    }
    if targets.len() == 1 {
        return Ok(vec![indexed_traversal_starts(
            index,
            targets[0],
            reverse,
            min_confidence,
            cancel,
        )?]);
    }

    struct QualifiedTarget<'a> {
        index: usize,
        trimmed: &'a str,
        symbol: &'a str,
    }

    let mut qualified: Vec<QualifiedTarget<'_>> = Vec::new();
    let mut qualified_by_leaf: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut non_qualified: Vec<usize> = Vec::new();

    for (ti, target) in targets.iter().enumerate() {
        match crate::query_match::classify(target) {
            crate::query_match::StartQuery::Qualified { symbol, .. } => {
                let qi = qualified.len();
                let leaf = symbol.rsplit('.').next().unwrap_or(symbol);
                qualified.push(QualifiedTarget {
                    index: ti,
                    trimmed: target.trim(),
                    symbol,
                });
                qualified_by_leaf.entry(leaf).or_default().push(qi);
            }
            _ => non_qualified.push(ti),
        }
    }

    let mut results: Vec<Option<Vec<(String, String)>>> = vec![None; targets.len()];

    if !qualified.is_empty() {
        let mut per_q_ids: Vec<Vec<u32>> = vec![Vec::new(); qualified.len()];
        let mut per_q_matched_file_or_mod: Vec<bool> = vec![false; qualified.len()];

        for (checked, (candidate, group)) in index.symbols(reverse).enumerate() {
            cancel.check_every(checked)?;
            let tail = candidate.rsplit("::").next().unwrap_or(candidate);
            let leaf = tail.rsplit('.').next().unwrap_or(tail);
            let bare = leaf.trim_start_matches(['-', '+']);

            let check_bucket =
                |bucket: &[usize],
                 per_q_ids: &mut [Vec<u32>],
                 per_q_matched_file_or_mod: &mut [bool]| {
                    for &qi in bucket {
                        let qt = &qualified[qi];
                        if !crate::query_match::symbol_matches(candidate, qt.symbol) {
                            continue;
                        }
                        for &id in group {
                            let path = if reverse {
                                index.target_file(id)
                            } else {
                                index.source_file(id)
                            };
                            if crate::query_match::qualified_file_or_module_matches(
                                qt.trimmed, candidate, path,
                            ) {
                                per_q_matched_file_or_mod[qi] = true;
                                per_q_ids[qi].push(id);
                            } else if crate::query_match::scoped_symbol_matches(
                                candidate, qt.trimmed,
                            ) {
                                per_q_ids[qi].push(id);
                            }
                        }
                    }
                };

            if let Some(bucket) = qualified_by_leaf.get(leaf) {
                check_bucket(bucket, &mut per_q_ids, &mut per_q_matched_file_or_mod);
            }
            if bare != leaf {
                if let Some(bucket) = qualified_by_leaf.get(bare) {
                    check_bucket(bucket, &mut per_q_ids, &mut per_q_matched_file_or_mod);
                }
            }
        }

        for (qi, qt) in qualified.iter().enumerate() {
            let mut ids = std::mem::take(&mut per_q_ids[qi]);
            let symbol_fallback = !ids.is_empty() && !per_q_matched_file_or_mod[qi];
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
            if symbol_fallback {
                refuse_ambiguous(targets[qt.index], &starts)?;
            }
            results[qt.index] = Some(starts);
        }
    }

    for ti in non_qualified {
        results[ti] = Some(indexed_traversal_starts(
            index,
            targets[ti],
            reverse,
            min_confidence,
            cancel,
        )?);
    }

    Ok(results.into_iter().map(|r| r.unwrap_or_default()).collect())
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

/// Default numerator for the share of edge budget reserved for direct (depth-1)
/// edges before spilling unused capacity to deeper hops (3/4 = 75%).
pub const DEFAULT_DEPTH1_QUOTA_NUMERATOR: usize = 3;

/// Default denominator for the share of edge budget reserved for direct
/// (depth-1) edges before spilling unused capacity to deeper hops.
pub const DEFAULT_DEPTH1_QUOTA_DENOMINATOR: usize = 4;

/// Configurable depth-stratified edge quota policy.
///
/// Reserves `ceil(capacity * depth1_share_numerator / depth1_share_denominator)`
/// edge slots for direct (depth-1) edges when deeper hops are also present,
/// spilling unused depth-1 slots to deeper hops (in ascending depth order) and
/// spilling unused deeper slots back to depth-1 so no budget is wasted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DepthQuotaConfig {
    pub depth1_share_numerator: usize,
    pub depth1_share_denominator: usize,
}

impl Default for DepthQuotaConfig {
    fn default() -> Self {
        Self {
            depth1_share_numerator: DEFAULT_DEPTH1_QUOTA_NUMERATOR,
            depth1_share_denominator: DEFAULT_DEPTH1_QUOTA_DENOMINATOR,
        }
    }
}

impl DepthQuotaConfig {
    /// Compute the number of slots reserved for depth-1 out of `capacity`.
    fn depth1_quota(self, capacity: usize) -> usize {
        if capacity == 0 {
            return 0;
        }
        let den = self.depth1_share_denominator.max(1);
        let num = self.depth1_share_numerator.min(den);
        if num == 0 {
            return 0;
        }
        // Ceiling division so small capacities (e.g. capacity == 1) still
        // prioritize depth-1 over deeper hops.
        capacity.saturating_mul(num).saturating_add(den - 1) / den
    }
}

/// Compute the shortest hop distance from `seeds` to every node reached by
/// `edges` in direction `reverse`.
///
/// Seeds have distance `0`; direct callers (when `reverse == true`) or direct
/// callees (when `reverse == false`) have distance `1`, and so on.
pub(super) fn compute_node_depths(
    seeds: &[String],
    edges: &[ResolvedEdge],
    reverse: bool,
) -> HashMap<String, usize> {
    let mut adjacency: HashMap<&str, Vec<&str>> = HashMap::new();
    for edge in edges {
        let (from, to) = if reverse {
            (edge.target_symbol.as_str(), edge.source_symbol.as_str())
        } else {
            (edge.source_symbol.as_str(), edge.target_symbol.as_str())
        };
        adjacency.entry(from).or_default().push(to);
    }

    let mut distances: HashMap<String, usize> = HashMap::new();
    let mut queue: VecDeque<&str> = VecDeque::new();
    for seed in seeds {
        if distances.insert(seed.clone(), 0).is_none() {
            queue.push_back(seed.as_str());
        }
    }
    while let Some(node) = queue.pop_front() {
        let dist = distances[node];
        if let Some(neighbors) = adjacency.get(node) {
            for &next in neighbors {
                if !distances.contains_key(next) {
                    distances.insert(next.to_string(), dist + 1);
                    queue.push_back(next);
                }
            }
        }
    }
    distances
}

/// Deterministic intra-bucket edge rank: highest confidence first, then file
/// and symbol tie-breakers.
fn cmp_edge_rank(a: &ResolvedEdge, b: &ResolvedEdge) -> std::cmp::Ordering {
    b.confidence
        .0
        .total_cmp(&a.confidence.0)
        .then_with(|| a.source_file.cmp(&b.source_file))
        .then_with(|| a.target_file.cmp(&b.target_file))
        .then_with(|| a.source_symbol.cmp(&b.source_symbol))
}

/// Partition `edges` by shortest hop depth, rank each depth bucket
/// deterministically, and order edges for `budget_take` using depth-stratified
/// quotas.
///
/// Returns `(ordered_edges, omitted_by_depth)`:
/// - The prefix of `ordered_edges` up to `capacity = token_budget / edge_cost`
///   is the exact depth-stratified selection that `budget_take` will keep.
/// - The remaining edges follow so `budget_take` preserves exact `total`,
///   `shown`, `hidden`, and `truncated` counts.
/// - `omitted_by_depth` records the exact count of dropped edges at every hop
///   depth where at least one edge was omitted.
pub(super) fn stratify_edges_by_depth(
    edges: Vec<ResolvedEdge>,
    node_depths: &HashMap<String, usize>,
    reverse: bool,
    max_depth: usize,
    token_budget: u32,
    edge_cost: u32,
    config: DepthQuotaConfig,
) -> (Vec<ResolvedEdge>, BTreeMap<usize, usize>) {
    let fallback_depth = max_depth.max(1);
    let mut buckets: BTreeMap<usize, Vec<ResolvedEdge>> = BTreeMap::new();
    for edge in edges {
        let from = if reverse {
            edge.target_symbol.as_str()
        } else {
            edge.source_symbol.as_str()
        };
        let hop_depth = node_depths
            .get(from)
            .map(|d| d.saturating_add(1))
            .unwrap_or(fallback_depth);
        buckets.entry(hop_depth).or_default().push(edge);
    }

    for bucket in buckets.values_mut() {
        bucket.sort_by(cmp_edge_rank);
    }

    let capacity = token_budget
        .checked_div(edge_cost)
        .map_or(usize::MAX, |slots| slots as usize);
    let total_edges: usize = buckets.values().map(Vec::len).sum();

    if total_edges <= capacity {
        let mut ordered = Vec::with_capacity(total_edges);
        for (_, mut bucket) in buckets {
            ordered.append(&mut bucket);
        }
        return (ordered, BTreeMap::new());
    }

    // Allocate slots per depth bucket:
    // 1. Reserve `depth1_quota` for depth 1 if deeper hops exist, otherwise give
    //    depth 1 up to `capacity`.
    // 2. Assign remaining slots to deeper hops in ascending depth order.
    // 3. Spill any still-unused deeper slots back to depth 1.
    let mut takes: BTreeMap<usize, usize> = BTreeMap::new();
    let has_deeper = buckets.keys().any(|&d| d > 1);
    let mut remaining = capacity;

    if let Some(d1) = buckets.get(&1) {
        let d1_cap = if has_deeper {
            config.depth1_quota(capacity)
        } else {
            capacity
        };
        let d1_take = d1.len().min(d1_cap).min(remaining);
        takes.insert(1, d1_take);
        remaining = remaining.saturating_sub(d1_take);
    }

    for (&depth, bucket) in &buckets {
        if depth <= 1 {
            continue;
        }
        let take = bucket.len().min(remaining);
        takes.insert(depth, take);
        remaining = remaining.saturating_sub(take);
    }

    // Spill any unused deeper capacity back into depth 1.
    if remaining > 0 {
        if let Some(d1) = buckets.get(&1) {
            let current = takes.get(&1).copied().unwrap_or(0);
            let extra = d1.len().saturating_sub(current).min(remaining);
            takes.insert(1, current + extra);
        }
    }

    let mut selected = Vec::with_capacity(capacity.min(total_edges));
    let mut dropped = Vec::with_capacity(total_edges.saturating_sub(capacity));
    let mut omitted_by_depth: BTreeMap<usize, usize> = BTreeMap::new();

    for (depth, mut bucket) in buckets {
        let take = takes.get(&depth).copied().unwrap_or(0).min(bucket.len());
        let omitted = bucket.len().saturating_sub(take);
        if omitted > 0 {
            omitted_by_depth.insert(depth, omitted);
        }
        let tail = bucket.split_off(take);
        selected.extend(bucket);
        dropped.extend(tail);
    }

    selected.extend(dropped);
    (selected, omitted_by_depth)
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
    pub(super) attribution_gap: Option<String>,
}

/// Reason attached to `ResolutionAvailability::Unavailable` when no target
/// resolved to an indexed traversal start.
pub(super) const NO_TARGET_MATCHED_REASON: &str = "no target matched an indexed traversal start";

impl BlastWalk {
    /// Typed honesty caveats for this walk, distinguishing depth-only stops,
    /// walk caps, corpus/unmatched coverage gaps, and radius attribution gaps.
    pub(super) fn honesty_summary(&self) -> crate::honesty::HonestySummary {
        let mut summary = crate::honesty::HonestySummary::from_traversal_stop(
            &self.stop,
            self.depth_cap,
            TRAVERSAL_MAX_NODES,
        );
        if !self.unresolved_seeds && !self.unmatched.is_empty() {
            summary.push_coverage_gap(
                crate::honesty::HonestyCategory::CoverageGap,
                Some(self.unmatched.len()),
                format!(
                    "{} target(s) matched no indexed traversal start and were skipped",
                    self.unmatched.len()
                ),
            );
        }
        if let Some(gap) = &self.coverage_gap {
            summary.push_coverage_gap(
                crate::honesty::HonestyCategory::CoverageGap,
                None,
                gap.clone(),
            );
        }
        if let Some(gap) = &self.attribution_gap {
            summary.push_coverage_gap(
                crate::honesty::HonestyCategory::UnresolvedAttribution,
                None,
                gap.clone(),
            );
        }
        summary
    }

    /// Why the walk is a lower bound, or `None` when it ran to completion:
    /// the legacy string form of [`Self::honesty_summary`]. Production code
    /// reads the typed summary; tests keep this view.
    #[cfg(test)]
    pub(super) fn incomplete_reason(&self) -> Option<String> {
        self.honesty_summary().legacy_walk_incomplete()
    }

    /// Sample each band and pack the bands into `token_budget`.
    ///
    /// The two trims are reported separately and neither touches a count:
    /// `nodes_omitted` per band, `hidden`/`truncated` for the band list.
    pub(super) fn into_radius(self, token_budget: u32) -> BlastRadius {
        let honesty = self.honesty_summary();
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
        radius.layers.merge_honesty(honesty);
        radius
    }

    /// Paginate the walk's bands deterministically under `token_budget`,
    /// resuming from `cursor` (if any) and binding `next_cursor` to
    /// `generation_id`.
    ///
    /// Bands are consumed sequentially in `(depth ASC, symbol ASC)` order so
    /// iterating until `next_cursor` is `None` yields every symbol across every
    /// band with zero duplicates and zero gaps.
    pub(super) fn into_radius_paginated(
        self,
        token_budget: u32,
        cursor: Option<&BlastBandCursor>,
        generation_id: Option<u32>,
    ) -> BlastRadius {
        let honesty = self.honesty_summary();
        let effective_page_limit = cursor
            .and_then(|c| c.page_limit)
            .unwrap_or(BLAST_LAYER_NODE_SAMPLE);
        let start_depth = cursor.map(|c| c.depth).unwrap_or(1).max(1);
        let after_symbol = cursor.and_then(|c| c.after_symbol.as_deref());

        let mut candidate_layers: Vec<BlastLayer> = Vec::new();
        let mut deferred_bands: Vec<(usize, u32)> = Vec::new();
        let mut hit_band_limit = false;

        for band in self.bands {
            if band.depth < start_depth {
                continue;
            }
            if hit_band_limit {
                deferred_bands.push((band.depth, band.node_count));
                continue;
            }
            let eligible: Vec<&String> = band
                .members
                .iter()
                .filter(|(sym, _)| {
                    if band.depth == start_depth {
                        after_symbol.is_none_or(|after| sym.as_str() > after)
                    } else {
                        true
                    }
                })
                .map(|(sym, _)| sym)
                .collect();
            if eligible.is_empty() {
                continue;
            }
            let take_count = eligible.len().min(effective_page_limit);
            let remaining_in_band = eligible.len().saturating_sub(take_count);
            let nodes: Vec<String> = eligible.into_iter().take(take_count).cloned().collect();
            let node_confidences: BTreeMap<String, f32> = nodes
                .iter()
                .filter_map(|sym| {
                    band.node_confidences
                        .get(sym)
                        .copied()
                        .map(|c| (sym.clone(), c))
                })
                .collect();
            candidate_layers.push(BlastLayer {
                depth: band.depth,
                nodes_omitted: u32::try_from(remaining_in_band).unwrap_or(u32::MAX),
                nodes,
                node_count: band.node_count,
                lowest_confidence: band.lowest_confidence,
                node_confidences,
                direct: Vec::new(),
                dispatch: Vec::new(),
            });
            if remaining_in_band > 0 {
                hit_band_limit = true;
            }
        }

        let seeds: Vec<String> = self.seeds.into_iter().map(|(symbol, _)| symbol).collect();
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

        let candidate_meta: Vec<(usize, u32)> = candidate_layers
            .iter()
            .map(|layer| {
                let eligible = u32::try_from(layer.nodes.len())
                    .unwrap_or(u32::MAX)
                    .saturating_add(layer.nodes_omitted);
                (layer.depth, eligible)
            })
            .collect();

        let fitted_len = fit_bands_paginated(&mut candidate_layers, band_budget);
        let mut overflow_bands: Vec<(usize, u32)> = candidate_meta[fitted_len..].to_vec();
        overflow_bands.extend(deferred_bands);
        candidate_layers.truncate(fitted_len);

        let mut layers_resp = budget_take(candidate_layers, band_budget, blast_layer_tokens);
        let emitted_len = layers_resp.items.len();
        if emitted_len < fitted_len {
            let mut withheld = candidate_meta[emitted_len..fitted_len].to_vec();
            withheld.extend(overflow_bands);
            overflow_bands = withheld;
        }

        let emitted_nodes: usize = layers_resp.items.iter().map(|l| l.nodes.len()).sum();
        let omitted_in_emitted: u32 = layers_resp
            .items
            .iter()
            .fold(0u32, |acc, l| acc.saturating_add(l.nodes_omitted));
        let omitted_in_overflow: u32 = overflow_bands
            .iter()
            .fold(0u32, |acc, (_, count)| acc.saturating_add(*count));
        let total_omitted = omitted_in_emitted.saturating_add(omitted_in_overflow);

        let next_cursor = if total_omitted == 0 {
            None
        } else if emitted_nodes == 0 {
            // Budget could not fit even a single symbol: fail closed without
            // emitting a cursor that would repeat the exact same position.
            layers_resp.truncated = true;
            None
        } else if let Some(last_layer) = layers_resp.items.last().filter(|l| l.nodes_omitted > 0) {
            Some(BlastBandCursor {
                depth: last_layer.depth,
                after_symbol: last_layer.nodes.last().cloned(),
                page_limit: Some(effective_page_limit),
                generation_id,
            })
        } else if let Some((next_depth, _)) = overflow_bands.first() {
            Some(BlastBandCursor {
                depth: *next_depth,
                after_symbol: None,
                page_limit: Some(effective_page_limit),
                generation_id,
            })
        } else {
            None
        };

        let mut radius = BlastRadius {
            seeds_omitted: seeds_total
                .saturating_sub(u32::try_from(listed.len()).unwrap_or(u32::MAX)),
            seeds: listed,
            seeds_total,
            unmatched_targets: self.unmatched,
            layers: layers_resp,
            total_impacted: self.total_impacted,
            nodes_omitted: total_omitted,
            next_cursor,
        };
        if self.unresolved_seeds {
            radius.layers.resolution = ResolutionAvailability::Unavailable {
                reason: NO_TARGET_MATCHED_REASON.to_string(),
            };
        }
        radius.layers.merge_honesty(honesty);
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
            if let Some(removed) = layer.nodes.pop() {
                layer.node_confidences.remove(&removed);
            }
        }
        if blast_layer_tokens(layer) > remaining {
            return;
        }
        let dropped = before - layer.nodes.len();
        if dropped > 0 {
            let kept: BTreeSet<&str> = layer.nodes.iter().map(String::as_str).collect();
            layer.direct.retain(|node| kept.contains(node.as_str()));
            layer.dispatch.retain(|node| kept.contains(node.as_str()));
            layer
                .node_confidences
                .retain(|node, _| kept.contains(node.as_str()));
            layer.nodes_omitted = layer
                .nodes_omitted
                .saturating_add(u32::try_from(dropped).unwrap_or(u32::MAX));
        }
        remaining -= blast_layer_tokens(layer);
    }
}

/// Paginated variant of [`fit_bands`]: returns the number of leading layers
/// that fit with at least one node, stopping immediately after the first
/// budget-trimmed layer so subsequent bands remain untouched for later pages.
fn fit_bands_paginated(layers: &mut [BlastLayer], token_budget: u32) -> usize {
    let mut remaining = token_budget;
    for (idx, layer) in layers.iter_mut().enumerate() {
        let before = layer.nodes.len();
        while blast_layer_tokens(layer) > remaining && !layer.nodes.is_empty() {
            if let Some(removed) = layer.nodes.pop() {
                layer.node_confidences.remove(&removed);
            }
        }
        if blast_layer_tokens(layer) > remaining || (before > 0 && layer.nodes.is_empty()) {
            return idx;
        }
        let dropped = before - layer.nodes.len();
        if dropped > 0 {
            let kept: BTreeSet<&str> = layer.nodes.iter().map(String::as_str).collect();
            layer.direct.retain(|node| kept.contains(node.as_str()));
            layer.dispatch.retain(|node| kept.contains(node.as_str()));
            layer
                .node_confidences
                .retain(|node, _| kept.contains(node.as_str()));
            layer.nodes_omitted = layer
                .nodes_omitted
                .saturating_add(u32::try_from(dropped).unwrap_or(u32::MAX));
            return idx + 1;
        }
        remaining -= blast_layer_tokens(layer);
    }
    layers.len()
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
    let layer_counts: Vec<u32> = layers.iter().map(|l| l.node_count).collect();
    let packed_layers = budget_take(layers, band_budget, blast_layer_tokens);
    let omitted_in_shown: u32 = packed_layers
        .items
        .iter()
        .fold(0u32, |acc, l| acc.saturating_add(l.nodes_omitted));
    let omitted_in_hidden: u32 = layer_counts
        .into_iter()
        .skip(packed_layers.items.len())
        .fold(0u32, u32::saturating_add);
    BlastRadius {
        seeds_omitted: seeds_total.saturating_sub(u32::try_from(listed.len()).unwrap_or(u32::MAX)),
        seeds: listed,
        seeds_total,
        unmatched_targets,
        layers: packed_layers,
        total_impacted,
        nodes_omitted: omitted_in_shown.saturating_add(omitted_in_hidden),
        next_cursor: None,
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

    #[test]
    fn fit_bands_prunes_node_confidences_and_charges_them_to_budget() {
        use super::{blast_layer_tokens, fit_bands};
        use crate::model::BlastLayer;
        use std::collections::BTreeMap;

        let long_a = format!("pkg/{}/alpha", "a".repeat(80));
        let long_b = format!("pkg/{}/beta", "b".repeat(80));
        let long_c = format!("pkg/{}/gamma", "c".repeat(80));

        let mut confs = BTreeMap::new();
        confs.insert(long_a.clone(), 0.9);
        confs.insert(long_b.clone(), 0.8);
        confs.insert(long_c.clone(), 0.7);

        let without_conf = BlastLayer {
            depth: 1,
            nodes: vec![long_a.clone()],
            node_count: 1,
            nodes_omitted: 0,
            lowest_confidence: Some(0.9),
            node_confidences: BTreeMap::new(),
            direct: Vec::new(),
            dispatch: Vec::new(),
        };
        let mut with_one_conf = without_conf.clone();
        with_one_conf.node_confidences.insert(long_a.clone(), 0.9);
        assert!(
            blast_layer_tokens(&with_one_conf) > blast_layer_tokens(&without_conf),
            "retained node_confidences must increase blast_layer_tokens"
        );

        // A budget that fits exactly one node + its confidence entry trims the
        // other two nodes and prunes their confidence entries.
        let one_node_budget = blast_layer_tokens(&with_one_conf);
        let mut layers = vec![BlastLayer {
            depth: 1,
            nodes: vec![long_a.clone(), long_b.clone(), long_c.clone()],
            node_count: 3,
            nodes_omitted: 0,
            lowest_confidence: Some(0.7),
            node_confidences: confs.clone(),
            direct: Vec::new(),
            dispatch: Vec::new(),
        }];
        fit_bands(&mut layers, one_node_budget);
        assert_eq!(layers[0].nodes, vec![long_a.clone()]);
        assert_eq!(layers[0].nodes_omitted, 2);
        assert_eq!(layers[0].node_confidences.len(), 1);
        assert_eq!(layers[0].node_confidences.get(&long_a), Some(&0.9));
        assert!(blast_layer_tokens(&layers[0]) <= one_node_budget);

        // When no trimming occurs, all confidence entries are preserved.
        let mut untrimmed = vec![BlastLayer {
            depth: 1,
            nodes: vec![long_a.clone(), long_b.clone(), long_c.clone()],
            node_count: 3,
            nodes_omitted: 0,
            lowest_confidence: Some(0.7),
            node_confidences: confs.clone(),
            direct: Vec::new(),
            dispatch: Vec::new(),
        }];
        fit_bands(&mut untrimmed, 10_000);
        assert_eq!(untrimmed[0].nodes.len(), 3);
        assert_eq!(untrimmed[0].node_confidences, confs);
    }

    #[test]
    fn blast_walk_into_radius_populates_typed_honesty_for_depth_stop_and_walk_cap() {
        use super::{BlastWalk, TraversalStop};
        use crate::honesty::{HonestyCategory, HonestyCaveat};

        let depth_walk = BlastWalk {
            seeds: vec![("src/a.rs::leaf".to_string(), "src/a.rs".to_string())],
            unmatched: Vec::new(),
            bands: Vec::new(),
            total_impacted: 0,
            stop: TraversalStop {
                depth_capped: true,
                ..TraversalStop::default()
            },
            depth_cap: 2,
            unresolved_seeds: false,
            coverage_gap: None,
            attribution_gap: None,
        };
        let depth_radius = depth_walk.into_radius(10_000);
        assert_eq!(depth_radius.layers.honesty.depth_only(), Some(2));
        assert!(matches!(
            depth_radius.layers.honesty.caveats.as_slice(),
            [HonestyCaveat::DepthStop { depth: 2, .. }]
        ));
        assert_eq!(
            depth_radius.layers.walk_incomplete,
            depth_radius.layers.honesty.legacy_walk_incomplete()
        );

        let capped_walk = BlastWalk {
            seeds: vec![("src/a.rs::leaf".to_string(), "src/a.rs".to_string())],
            unmatched: vec!["src/missing.rs::nope".to_string()],
            bands: Vec::new(),
            total_impacted: 0,
            stop: TraversalStop {
                node_capped: true,
                ..TraversalStop::default()
            },
            depth_cap: 3,
            unresolved_seeds: false,
            coverage_gap: Some("corpus had a partial file".to_string()),
            attribution_gap: Some("3 unresolved call site(s)".to_string()),
        };
        let capped_radius = capped_walk.into_radius(10_000);
        assert!(
            capped_radius
                .layers
                .honesty
                .caveats
                .iter()
                .any(|c| matches!(
                    c,
                    HonestyCaveat::WalkCap {
                        category: HonestyCategory::NodeLimit,
                        ..
                    }
                )),
            "expected NodeLimit WalkCap caveat: {:?}",
            capped_radius.layers.honesty
        );
        assert!(
            capped_radius
                .layers
                .honesty
                .caveats
                .iter()
                .any(|c| matches!(
                    c,
                    HonestyCaveat::CoverageGap {
                        category: HonestyCategory::CoverageGap,
                        count: Some(1),
                        ..
                    }
                )),
            "expected unmatched CoverageGap caveat: {:?}",
            capped_radius.layers.honesty
        );
        assert!(
            capped_radius
                .layers
                .honesty
                .caveats
                .iter()
                .any(|c| matches!(
                    c,
                    HonestyCaveat::CoverageGap {
                        category: HonestyCategory::UnresolvedAttribution,
                        ..
                    }
                )),
            "expected UnresolvedAttribution caveat: {:?}",
            capped_radius.layers.honesty
        );
        assert_eq!(
            capped_radius.layers.walk_incomplete,
            capped_radius.layers.honesty.legacy_walk_incomplete()
        );
    }

    #[cfg(feature = "parse")]
    #[test]
    fn impact_layered_many_and_affected_tests_populate_typed_honesty_caveats() {
        use crate::honesty::{HonestyCategory, HonestyCaveat};
        use crate::StoreQueryEngine;
        use devmap_store::Store;

        // 1. Depth-only stop on a 2-hop chain with a test at depth 2.
        let store = Store::open_in_memory().unwrap();
        let extractions = vec![
            devmap_extract::extract_file("src/leaf.rs", "pub fn leaf(x: i32) -> i32 { x + 1 }\n"),
            devmap_extract::extract_file(
                "src/mid.rs",
                "use crate::leaf::leaf;\npub fn mid(x: i32) -> i32 { leaf(x) }\n",
            ),
            devmap_extract::extract_file(
                "tests/entry_test.rs",
                "use crate::mid::mid;\n#[test]\nfn test_entry() { assert_eq!(mid(1), 2); }\n",
            ),
        ];
        let mut resolver = devmap_resolve::Resolver::new();
        resolver.index_extractions(&extractions);
        let resolution = resolver.resolve_all(&extractions).unwrap();
        let analysis = devmap_analyze::analyze(&extractions, &resolution);
        store
            .save_generation(&extractions, &resolution, &analysis)
            .unwrap();

        let engine = StoreQueryEngine::new(&store);
        let seeds = vec!["src/leaf.rs::leaf".to_string()];

        let layered = engine.impact_layered_many(&seeds, 60_000, 0.0, 1).unwrap();
        assert!(
            layered
                .blast_radius
                .layers
                .honesty
                .caveats
                .iter()
                .any(|c| matches!(c, HonestyCaveat::DepthStop { depth: 1, .. })),
            "expected DepthStop on blast_radius.layers: {:?}",
            layered.blast_radius.layers.honesty
        );
        assert_eq!(
            layered.blast_radius.layers.walk_incomplete,
            layered.blast_radius.layers.honesty.legacy_walk_incomplete()
        );
        assert!(
            layered
                .edges
                .honesty
                .caveats
                .iter()
                .any(|c| matches!(c, HonestyCaveat::DepthStop { depth: 1, .. })),
            "expected DepthStop on edges: {:?}",
            layered.edges.honesty
        );

        let test_syms = engine.latest_test_entry_symbols().unwrap();
        let affected = engine
            .affected_tests_with_symbols(&seeds, 60_000, 0.0, 1, &test_syms)
            .unwrap();
        assert!(
            affected
                .tests
                .honesty
                .caveats
                .iter()
                .any(|c| matches!(c, HonestyCaveat::DepthStop { depth: 1, .. })),
            "expected DepthStop on affected.tests: {:?}",
            affected.tests.honesty
        );
        assert!(
            affected
                .blast_radius
                .layers
                .honesty
                .caveats
                .iter()
                .any(|c| matches!(c, HonestyCaveat::DepthStop { depth: 1, .. })),
            "expected DepthStop on affected.blast_radius.layers: {:?}",
            affected.blast_radius.layers.honesty
        );
        assert_eq!(
            affected.tests.walk_incomplete,
            affected.tests.honesty.legacy_walk_incomplete()
        );

        // 2. Parse failure + unresolved attribution emit distinct typed CoverageGap categories.
        let store_gap = Store::open_in_memory().unwrap();
        let gap_extractions = vec![
            devmap_extract::extract_file("src/lib.rs", "pub fn target(x: i32) -> i32 { x + 1 }\n"),
            devmap_extract::extract_file(
                "src/caller.rs",
                "use crate::lib::target;\npub fn caller(dyn_obj: Unknown) -> i32 {\n    dyn_obj.target();\n    target(1)\n}\n",
            ),
            devmap_extract::extract_file("src/broken.rs", "pub fn broken( {\n    let = ;\n"),
        ];
        let mut gap_resolver = devmap_resolve::Resolver::new();
        gap_resolver.index_extractions(&gap_extractions);
        let gap_resolution = gap_resolver.resolve_all(&gap_extractions).unwrap();
        let gap_analysis = devmap_analyze::analyze(&gap_extractions, &gap_resolution);
        store_gap
            .save_generation(&gap_extractions, &gap_resolution, &gap_analysis)
            .unwrap();

        let gap_engine = StoreQueryEngine::new(&store_gap);
        let gap_layered = gap_engine
            .impact_layered_many(&["src/lib.rs::target".to_string()], 60_000, 0.0, 3)
            .unwrap();
        assert!(
            gap_layered
                .blast_radius
                .layers
                .honesty
                .caveats
                .iter()
                .any(|c| matches!(
                    c,
                    HonestyCaveat::CoverageGap {
                        category: HonestyCategory::CoverageGap | HonestyCategory::ParseFailure,
                        ..
                    }
                )),
            "expected CoverageGap/ParseFailure on blast_radius.layers: {:?}",
            gap_layered.blast_radius.layers.honesty
        );
        assert!(
            gap_layered
                .blast_radius
                .layers
                .honesty
                .caveats
                .iter()
                .any(|c| matches!(
                    c,
                    HonestyCaveat::CoverageGap {
                        category: HonestyCategory::UnresolvedAttribution,
                        ..
                    }
                )),
            "expected UnresolvedAttribution on blast_radius.layers: {:?}",
            gap_layered.blast_radius.layers.honesty
        );
        assert_eq!(
            gap_layered.blast_radius.layers.walk_incomplete,
            gap_layered
                .blast_radius
                .layers
                .honesty
                .legacy_walk_incomplete()
        );
    }

    #[test]
    fn stratify_edges_by_depth_prioritizes_depth1_and_spills_unused_budget() {
        use super::{compute_node_depths, stratify_edges_by_depth, DepthQuotaConfig};
        use crate::engine::EDGE_TOKENS;

        let edge_with_files = |src_file: &str, src_sym: &str, tgt_file: &str, tgt_sym: &str| {
            ResolvedEdge::resolved(
                src_file.to_string(),
                tgt_file.to_string(),
                src_sym.to_string(),
                tgt_sym.to_string(),
                EdgeKind::Calls,
                Arc::new(Resolution::ReceiverType {
                    target_symbol: tgt_sym.to_string(),
                    target_file: tgt_file.to_string(),
                    receiver_type: "T".to_string(),
                }),
                None,
            )
        };

        // 10 depth-1 callers in alphabetically-late `z_direct.rs`,
        // 10 depth-2 callers in alphabetically-early `a_mid.rs`,
        // 10 depth-3 callers in alphabetically-earliest `a_deep.rs`.
        let mut edges = Vec::new();
        for i in 0..10 {
            let d1 = format!("z_direct.rs::d1_{i:02}");
            let d2 = format!("a_mid.rs::d2_{i:02}");
            let d3 = format!("a_deep.rs::d3_{i:02}");
            edges.push(edge_with_files(
                "z_direct.rs",
                &d1,
                "core.rs",
                "core.rs::hub",
            ));
            edges.push(edge_with_files("a_mid.rs", &d2, "z_direct.rs", &d1));
            edges.push(edge_with_files("a_deep.rs", &d3, "a_mid.rs", &d2));
        }

        let seeds = vec!["core.rs::hub".to_string()];
        let node_depths = compute_node_depths(&seeds, &edges, true);

        // Budget for 8 edges (200 tokens): default 3/4 quota reserves 6 slots
        // for depth-1 and allocates 2 slots to depth-2 (0 to depth-3).
        let (ordered, omitted) = stratify_edges_by_depth(
            edges.clone(),
            &node_depths,
            true,
            3,
            8 * EDGE_TOKENS,
            EDGE_TOKENS,
            DepthQuotaConfig::default(),
        );
        let kept = &ordered[..8];
        let kept_d1 = kept
            .iter()
            .filter(|e| e.source_file == "z_direct.rs")
            .count();
        let kept_d2 = kept.iter().filter(|e| e.source_file == "a_mid.rs").count();
        let kept_d3 = kept.iter().filter(|e| e.source_file == "a_deep.rs").count();
        assert_eq!(kept_d1, 6, "depth-1 should receive its 75% majority quota");
        assert_eq!(kept_d2, 2, "depth-2 should receive the remaining 25%");
        assert_eq!(kept_d3, 0, "depth-3 should wait behind depth-2");
        assert_eq!(omitted.get(&1), Some(&4));
        assert_eq!(omitted.get(&2), Some(&8));
        assert_eq!(omitted.get(&3), Some(&10));

        // Spill unused depth-1 budget into depth-2: only 2 depth-1 edges and
        // 10 depth-2 edges under an 8-edge budget -> depth-1 gets 2, depth-2 gets 6.
        let mut sparse_d1 = Vec::new();
        sparse_d1.push(edge_with_files(
            "z_direct.rs",
            "z_direct.rs::d1_0",
            "core.rs",
            "core.rs::hub",
        ));
        sparse_d1.push(edge_with_files(
            "z_direct.rs",
            "z_direct.rs::d1_1",
            "core.rs",
            "core.rs::hub",
        ));
        for i in 0..10 {
            let d2 = format!("a_mid.rs::d2_{i:02}");
            sparse_d1.push(edge_with_files(
                "a_mid.rs",
                &d2,
                "z_direct.rs",
                "z_direct.rs::d1_0",
            ));
        }
        let sparse_depths = compute_node_depths(&seeds, &sparse_d1, true);
        let (sparse_ordered, sparse_omitted) = stratify_edges_by_depth(
            sparse_d1,
            &sparse_depths,
            true,
            3,
            8 * EDGE_TOKENS,
            EDGE_TOKENS,
            DepthQuotaConfig::default(),
        );
        let sparse_kept = &sparse_ordered[..8];
        assert_eq!(
            sparse_kept
                .iter()
                .filter(|e| e.source_file == "z_direct.rs")
                .count(),
            2
        );
        assert_eq!(
            sparse_kept
                .iter()
                .filter(|e| e.source_file == "a_mid.rs")
                .count(),
            6,
            "unused depth-1 quota must spill into depth-2"
        );
        assert_eq!(sparse_omitted.get(&1), None);
        assert_eq!(sparse_omitted.get(&2), Some(&4));
    }
}
