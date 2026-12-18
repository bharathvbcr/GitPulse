use super::dependencies::{
    dependency_note, dependency_order, shadowed_symbol_count, DependencyFacts, InboundTarget,
};
use super::gaps::{empty_single_term_search_note, CallBlindStarts};
use super::traversal::{symbol_not_indexed_reason, MAX_NEAR_MATCH_CANDIDATES};
use super::{
    attach_component_note, attribution_coverage_gap, budget_take, byte_span_to_line_range,
    cap_source_span, empty_result_gap, file_edge_coverage_gap, reached_by, search_coverage_gap,
    traversed_resolution_edges, unavailable_response, QueryEngine, RadiusSide, MAX_TRAVERSAL_DEPTH,
};
use crate::model::{Request, ResolutionAvailability, Response, SymbolHit};
use devmap_analyze::traversal::{traverse_graph_indexed, AdjacencyIndex, TraversalOptions};
use devmap_extract::model::{Extraction, ParseOutcome};
use devmap_resolve::model::{ResolutionResult, ResolvedEdge};
use std::collections::BTreeSet;

impl<'a> QueryEngine<'a> {
    pub fn new(extractions: &'a [Extraction], resolution: &'a ResolutionResult) -> Self {
        let rate = devmap_analyze::resolution_rate(extractions, resolution);
        let attribution = devmap_analyze::AttributionCoverage {
            unresolved_sites: rate.unresolved_sites,
            explained_sites: rate.explained_sites,
        };
        Self {
            extractions,
            resolution,
            coverage_gap: devmap_analyze::extraction_coverage(extractions).degraded_reason(),
            attribution_gap: attribution_coverage_gap(
                Some(resolution.unresolved.len()),
                Some(&attribution),
            ),
        }
    }

    pub fn search(&self, req: Request<String>) -> Response<SymbolHit> {
        if req.query.trim().is_empty() {
            return Response {
                index_state: crate::model::IndexState::Ready,
                recovery_action: None,
                source_freshness: crate::model::SourceFreshness::unverified(
                    "whole-tree source freshness was not checked for this answer",
                ),
                items: Vec::new(),
                shown: 0,
                hidden: 0,
                total: 0,
                truncated: false,
                tokens_used: 0,
                resolution: ResolutionAvailability::Available,
                walk_incomplete: None,
                honesty: crate::honesty::HonestySummary::default(),
                rungs: None,
                dead_clusters: None,
                dead_clusters_truncated: 0,
                dead_clusters_incomplete: None,
                unreachable_files: None,
                unwired_candidates: None,
                unwired_candidates_detailed: None,
                unwired_excluded: None,
                unwired_incomplete: None,
                excluded: None,
                unresolved_namesakes: None,
                note: None,
                scope: None,
                recovery: None,
                access_accounting: None,
                delta_basis: None,
            };
        }
        let q_lower = req.query.to_lowercase();
        let q_trimmed = req.query.trim();
        let mut hits = Vec::new();

        for ext in self.extractions {
            let path_l = ext.file_path.to_lowercase();
            for sym in &ext.symbols {
                let name_l = sym.name.to_lowercase();
                let qn_l = sym.qualified_name.to_lowercase();
                let qualified_hit = q_lower.contains("::")
                    && crate::query_match::traversal_start_matches(
                        q_trimmed,
                        &sym.qualified_name,
                        &ext.file_path,
                    )
                    || (q_lower.contains("::")
                        && crate::query_match::traversal_start_matches(&q_lower, &qn_l, &path_l));
                if !(name_l.contains(&q_lower) || qn_l.contains(&q_lower) || qualified_hit) {
                    continue;
                }
                let score = if name_l == q_lower || qn_l == q_lower || qualified_hit {
                    1.0
                } else if name_l.starts_with(&q_lower) {
                    0.95
                } else {
                    0.8
                };
                let disk_content = if ext.source_code.is_none() {
                    // In-memory engine: extractions are supplied by the caller,
                    // who is already running at the repo root, so the stored
                    // relative path is correct here.
                    std::fs::read_to_string(&ext.file_path).ok()
                } else {
                    None
                };
                let source_unavailable_reason = (ext.source_code.is_none()
                    && disk_content.is_none())
                .then(|| format!("source unavailable at query time for {:?}", ext.file_path));
                let code_str = ext
                    .source_code
                    .as_deref()
                    .or(disk_content.as_deref())
                    .unwrap_or("");
                // The in-memory engine reads its own source, so it withholds
                // a secret file's text itself, as `hit_from_stored` does.
                let withheld = devmap_extract::secret::is_secret_path(&ext.file_path)
                    .then(|| devmap_extract::secret::WITHHELD_SECRET_PATH.to_string());
                let source_span = code_str
                    .get(sym.span.start_byte..sym.span.end_byte)
                    .filter(|_| withheld.is_none())
                    .unwrap_or("")
                    .to_string();
                let line_span = byte_span_to_line_range(code_str, &sym.span);
                // Capped for the same reason as the store-backed search above:
                // this engine shares the cost function, so it shares the bug.
                let (source_span, source_span_omitted_bytes) =
                    cap_source_span(source_span, req.token_budget);

                hits.push(SymbolHit {
                    symbol_name: sym.name.clone(),
                    qualified_name: sym.qualified_name.clone(),
                    file_path: ext.file_path.clone(),
                    kind: format!("{:?}", sym.kind),
                    span: line_span,
                    source_span,
                    source_unavailable_reason,
                    source_span_omitted_bytes,
                    source_indent: None,
                    withheld,
                    score,
                });
            }
        }

        // Rank before truncating (T1–T4).
        hits.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.file_path.cmp(&b.file_path))
                .then_with(|| a.symbol_name.cmp(&b.symbol_name))
                .then_with(|| a.span.cmp(&b.span))
        });

        let mut response = budget_take(hits, req.token_budget, |hit| {
            u32::try_from(hit.source_span.len() / 4)
                .unwrap_or(u32::MAX)
                .saturating_add(20)
        });
        // The same caveat the store-backed search carries, from the same owner
        // asked of what this engine actually has. A refused extraction in the
        // slice hides its symbols from this loop exactly as a refused row hides
        // them from the index, so one engine disclosing and the other not would
        // let the same corpus answer differently depending on which was asked.
        //
        // Composed, not assigned: `budget_take` sets its own reason when the
        // page was cut.
        response.walk_incomplete = devmap_analyze::combine_reasons(
            response.walk_incomplete.take(),
            devmap_analyze::combine_reasons(
                search_coverage_gap(
                    devmap_analyze::extraction_coverage(self.extractions).degraded_reason(),
                ),
                // Same owner, same sentence: an empty answer from this engine
                // means exactly what an empty answer from the store-backed one
                // means, and must say so identically. This engine matches by
                // substring over names rather than through FTS, so its zero has
                // a different *cause* — but the same thing is true of it, which
                // is that it never read a file body.
                empty_result_gap(response.total, &req.query),
            ),
        );
        let note = empty_single_term_search_note(response.total, &req.query);
        attach_component_note(&mut response, note);
        if response.total == 0 && !req.query.trim().is_empty() {
            response.recovery = Some(crate::recovery::search_empty_hint(req.query.trim()));
        }
        response
    }

    /// What the target depends on: its outbound edges.
    ///
    /// An indexed file path answers the edges written in that file. Any other
    /// query is a symbol (`name`, `Type.method`, `file::symbol`) resolved by the
    /// same matcher `impact` uses, and answers that symbol's own outbound
    /// edges. A bare name with several namesakes is refused with its candidates,
    /// as the store-backed engine refuses it. Inbound edges are never listed
    /// here; when they are all there is, the answer says how many there were.
    pub fn dependencies(&self, req: Request<String>) -> Response<ResolvedEdge> {
        if let Err(error) = devmap_store::checked_min_confidence(req.min_confidence) {
            return unavailable_response(ResolutionAvailability::Unavailable {
                reason: error.to_string(),
            });
        }
        let raw_query = &req.query;
        let normalized_query = crate::path_norm::normalize_query_target(raw_query, None);
        let extraction = self
            .extractions
            .iter()
            .find(|extraction| extraction.file_path == normalized_query);
        if let Some(extraction) = extraction {
            if matches!(extraction.parse_outcome, ParseOutcome::Failed { .. }) {
                return unavailable_response(ResolutionAvailability::Unavailable {
                    reason: format!("{raw_query} could not be parsed"),
                });
            }
        }
        let target = normalized_query.as_str();
        // A file query reads every edge written in the file; a symbol query reads
        // the edges leaving the `(symbol, file)` nodes it names.
        let mut outbound_nodes: Option<BTreeSet<(String, String)>> = None;
        let mut inbound_nodes: BTreeSet<(String, String)> = BTreeSet::new();
        let mut call_blind = CallBlindStarts::default();
        let (file_gap, sites, side, shadowed_symbols) = match extraction {
            Some(extraction) => {
                let symbols =
                    self.resolution.edges.iter().flat_map(|edge| {
                        [edge.source_symbol.as_str(), edge.target_symbol.as_str()]
                    });
                (
                    file_edge_coverage_gap(&extraction.parse_outcome),
                    BTreeSet::from([(normalized_query.clone(), normalized_query.clone())]),
                    RadiusSide::FileCallees,
                    shadowed_symbol_count(&normalized_query, symbols),
                )
            }
            None => {
                let outbound: BTreeSet<(String, String)> =
                    super::traversal_starts(&self.resolution.edges, target, false)
                        .into_iter()
                        .collect();
                inbound_nodes = super::traversal_starts(&self.resolution.edges, target, true)
                    .into_iter()
                    .collect();
                let named: BTreeSet<(String, String)> = outbound
                    .iter()
                    .cloned()
                    .chain(inbound_nodes.iter().cloned())
                    .collect();
                let pure_scoped_symbol = matches!(
                    crate::query_match::classify(target),
                    crate::query_match::StartQuery::Qualified { .. }
                ) && !named.iter().any(|(sym, file)| {
                    crate::query_match::qualified_file_or_module_matches(target, sym, file)
                });
                if pure_scoped_symbol
                    || matches!(
                        crate::query_match::classify(target),
                        crate::query_match::StartQuery::Symbol(_)
                    )
                {
                    if let Err(error) = super::traversal::refuse_ambiguous(
                        target,
                        &named.iter().cloned().collect::<Vec<_>>(),
                    ) {
                        return unavailable_response(ResolutionAvailability::Unavailable {
                            reason: error.to_string(),
                        });
                    }
                }
                if named.is_empty() {
                    let label = if target.is_empty() {
                        raw_query.as_str()
                    } else {
                        target
                    };
                    let suggestions = crate::recovery::suggest_symbols_from_resolved_edges(
                        &self.resolution.edges,
                        target,
                    );
                    let inline_candidates =
                        &suggestions[..suggestions.len().min(MAX_NEAR_MATCH_CANDIDATES)];
                    let reason = symbol_not_indexed_reason(label, inline_candidates);
                    let (_, hint) = crate::recovery::symbol_miss_hint(label, suggestions, None);
                    let mut response =
                        unavailable_response(ResolutionAvailability::Unavailable { reason });
                    response.recovery = Some(hint);
                    return response;
                }
                let files: BTreeSet<&str> = named.iter().map(|(_, file)| file.as_str()).collect();
                for path in files {
                    match self.extractions.iter().find(|e| e.file_path == path) {
                        Some(e) => call_blind.record(
                            &e.file_path,
                            &e.language,
                            &e.engine,
                            &e.parse_outcome,
                        ),
                        None => call_blind.checked += 1,
                    }
                }
                outbound_nodes = Some(outbound);
                (None, named, RadiusSide::Callees, 0)
            }
        };
        let file_sites = self.radius_attribution_gap(&sites, side);
        let coverage_gap = devmap_analyze::combine_reasons(
            file_gap,
            devmap_analyze::combine_reasons(self.coverage_gap.clone(), file_sites),
        );
        let inbound_target = match &outbound_nodes {
            None => InboundTarget::File(&normalized_query),
            Some(_) => InboundTarget::Symbols(&inbound_nodes),
        };
        let mut deps = Vec::new();
        let mut inbound = 0usize;
        for edge in &self.resolution.edges {
            if edge.confidence.0 < req.min_confidence {
                continue;
            }
            let outbound = match &outbound_nodes {
                None => edge.source_file == normalized_query,
                Some(nodes) => {
                    nodes.contains(&(edge.source_symbol.clone(), edge.source_file.clone()))
                }
            };
            if outbound {
                deps.push(edge.clone());
            } else if inbound_target.admits(
                &edge.source_file,
                &edge.source_symbol,
                &edge.target_file,
                &edge.target_symbol,
            ) {
                inbound += 1;
            }
        }

        let outbound_before_rung = deps.len();
        deps.sort_by(dependency_order);
        if outbound_nodes.is_some() && deps.is_empty() {
            if let Some(reason) = call_blind.refusal_when_empty(raw_query) {
                let mut response =
                    unavailable_response(ResolutionAvailability::Unavailable { reason });
                response.walk_incomplete = coverage_gap;
                return response;
            }
        }
        // `dependencies` here takes no rung floor, so the cut never empties it.
        let note = dependency_note(&DependencyFacts {
            query: &normalized_query,
            outbound_before_rung,
            outbound_after_rung: deps.len(),
            inbound,
            min_rung: None,
            shadowed_symbols,
        });
        let mut response = budget_take(deps, req.token_budget, |_| 25);
        response.note = note;
        response.walk_incomplete = devmap_analyze::combine_reasons(
            devmap_analyze::combine_reasons(response.walk_incomplete.take(), coverage_gap),
            call_blind.reason(),
        );
        response
    }

    /// Inbound blast radius (impact) with parametric depth (closes G8).
    pub fn impact(&self, req: Request<String>) -> Response<ResolvedEdge> {
        if let Err(error) = devmap_store::checked_min_confidence(req.min_confidence) {
            return unavailable_response(ResolutionAvailability::Unavailable {
                reason: error.to_string(),
            });
        }
        let normalized_target = crate::path_norm::normalize_query_target(&req.query, None);
        let target = normalized_target.as_str();
        let starts: BTreeSet<(String, String)> = self
            .resolution
            .edges
            .iter()
            .filter(|edge| {
                crate::query_match::traversal_start_matches(
                    target,
                    &edge.target_symbol,
                    &edge.target_file,
                )
            })
            .map(|edge| (edge.target_symbol.clone(), edge.target_file.clone()))
            .collect();
        let start: Vec<String> = starts.iter().map(|(symbol, _)| symbol.clone()).collect();
        if start.is_empty() {
            let mut response = unavailable_response(ResolutionAvailability::Unavailable {
                reason: format!("{target} has no indexed inbound target"),
            });
            response.walk_incomplete = self.coverage_gap.clone();
            return response;
        }
        let opts = TraversalOptions {
            max_depth: req.max_depth.min(MAX_TRAVERSAL_DEPTH),
            max_nodes: 5000,
            reverse: true,
        };
        let index = AdjacencyIndex::build(&self.resolution.edges, opts.reverse)
            .with_min_confidence(req.min_confidence);
        let walk = traverse_graph_indexed(&start, &index, opts.limits());
        let mut inbound =
            traversed_resolution_edges(&walk, &self.resolution.edges, req.min_confidence);
        inbound.sort_by(|a, b| {
            b.confidence
                .0
                .total_cmp(&a.confidence.0)
                .then_with(|| a.source_file.cmp(&b.source_file))
                .then_with(|| a.target_file.cmp(&b.target_file))
                .then_with(|| a.source_symbol.cmp(&b.source_symbol))
        });
        let radius =
            self.radius_attribution_gap(&reached_by(starts, &inbound), RadiusSide::Callers);
        let mut response = budget_take(inbound, req.token_budget, |_| 25);
        // The walk's own "I stopped looking" signal, carried the way
        // `StoreQueryEngine::traverse` carries it (engine.rs, `traverse`).
        // Discarding it published a depth-capped walk as a complete answer:
        // over a four-hop chain at depth 2 the traversal computes *"stopped at
        // depth 2; the result is a lower bound, not the full blast radius"* and
        // the response said `truncated: false, walk_incomplete: None`. For
        // `impact` in particular that is the reading that gets a live symbol
        // deleted — an incomplete blast radius is indistinguishable from a small
        // one.
        response.walk_incomplete = devmap_analyze::combine_reasons(
            walk.stop.reason(opts.max_depth, opts.max_nodes),
            devmap_analyze::combine_reasons(self.coverage_gap.clone(), radius),
        );
        response
    }

    /// Outbound trace with parametric depth (closes G8).
    pub fn trace(&self, req: Request<String>) -> Response<ResolvedEdge> {
        if let Err(error) = devmap_store::checked_min_confidence(req.min_confidence) {
            return unavailable_response(ResolutionAvailability::Unavailable {
                reason: error.to_string(),
            });
        }
        let normalized_target = crate::path_norm::normalize_query_target(&req.query, None);
        let target = normalized_target.as_str();
        let starts: BTreeSet<(String, String)> = self
            .resolution
            .edges
            .iter()
            .filter(|edge| {
                crate::query_match::traversal_start_matches(
                    target,
                    &edge.source_symbol,
                    &edge.source_file,
                )
            })
            .map(|edge| (edge.source_symbol.clone(), edge.source_file.clone()))
            .collect();
        let start: Vec<String> = starts.iter().map(|(symbol, _)| symbol.clone()).collect();
        if start.is_empty() {
            let mut response = unavailable_response(ResolutionAvailability::Unavailable {
                reason: format!("{target} has no indexed outbound source"),
            });
            // As the store engine asks: a symbol whose every call went unbound
            // is no outbound start, and those calls are what is missing.
            let named = match crate::query_match::classify(target) {
                crate::query_match::StartQuery::Qualified { file, .. } => {
                    Some((RadiusSide::Callees, (target.to_string(), file.to_string())))
                }
                crate::query_match::StartQuery::Path(path) => Some((
                    RadiusSide::FileCallees,
                    (path.to_string(), path.to_string()),
                )),
                crate::query_match::StartQuery::Symbol(_)
                | crate::query_match::StartQuery::Nothing => None,
            };
            let radius = named
                .and_then(|(side, key)| self.radius_attribution_gap(&BTreeSet::from([key]), side));
            response.walk_incomplete =
                devmap_analyze::combine_reasons(self.coverage_gap.clone(), radius);
            return response;
        }
        let opts = TraversalOptions {
            max_depth: req.max_depth.min(MAX_TRAVERSAL_DEPTH),
            max_nodes: 5000,
            reverse: false,
        };
        let index = AdjacencyIndex::build(&self.resolution.edges, opts.reverse)
            .with_min_confidence(req.min_confidence);
        let walk = traverse_graph_indexed(&start, &index, opts.limits());
        let mut outbound =
            traversed_resolution_edges(&walk, &self.resolution.edges, req.min_confidence);
        outbound.sort_by(|a, b| {
            b.confidence
                .0
                .total_cmp(&a.confidence.0)
                .then_with(|| a.source_file.cmp(&b.source_file))
                .then_with(|| a.target_file.cmp(&b.target_file))
                .then_with(|| a.source_symbol.cmp(&b.source_symbol))
        });
        let radius =
            self.radius_attribution_gap(&reached_by(starts, &outbound), RadiusSide::Callees);
        let mut response = budget_take(outbound, req.token_budget, |_| 25);
        // Same signal, same reason as `impact` above.
        response.walk_incomplete = devmap_analyze::combine_reasons(
            walk.stop.reason(opts.max_depth, opts.max_nodes),
            devmap_analyze::combine_reasons(self.coverage_gap.clone(), radius),
        );
        response
    }
}
