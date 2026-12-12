//! Shared logic for bi-directional symbol access queries (`targets`, `accessors`, `both`).
//!
//! Both [`crate::StoreQueryEngine::accesses`] and [`crate::QueryEngine::accesses`]
//! route through here so mode classification, pre-filter accounting, deterministic
//! ordering, and budget truncation stay identical across engines.

use std::cmp::Ordering;
use std::collections::BTreeSet;

use devmap_resolve::model::{AccessMode, ResolvedEdge};

use super::budget::budget_take;
use super::traversal::EDGE_TOKENS;
use crate::model::{AccessAccounting, Response};
use crate::rung::Rung;

/// Maximum access edges collected per direction before stopping early and
/// marking `access_accounting.truncated = true` + `walk_incomplete`.
pub const MAX_ACCESS_EDGES: usize = 5_000;

/// Resolve an edge's effective [`AccessMode`].
///
/// Legacy generations and edges without recorded access-mode metadata MUST be
/// classified as [`AccessMode::Unrecorded`], never coerced to [`AccessMode::Read`].
pub fn effective_access_mode(edge: &ResolvedEdge) -> AccessMode {
    edge.access_mode.unwrap_or(AccessMode::Unrecorded)
}

fn mode_sort_rank(mode: AccessMode) -> u8 {
    match mode {
        AccessMode::Write => 0,
        AccessMode::ReadWrite => 1,
        AccessMode::Read => 2,
        AccessMode::Unrecorded => 3,
    }
}

/// Deterministic ordering for symbol access results.
///
/// Orders by confidence descending, then mutation priority
/// (`write`, `read_write`, `read`, `unrecorded`), then full edge identity so
/// truncated pages are stable across runs and engines.
pub fn access_order(a: &ResolvedEdge, b: &ResolvedEdge) -> Ordering {
    b.confidence
        .0
        .total_cmp(&a.confidence.0)
        .then_with(|| {
            mode_sort_rank(effective_access_mode(a)).cmp(&mode_sort_rank(effective_access_mode(b)))
        })
        .then_with(|| a.source_file.cmp(&b.source_file))
        .then_with(|| a.source_symbol.cmp(&b.source_symbol))
        .then_with(|| a.target_file.cmp(&b.target_file))
        .then_with(|| a.target_symbol.cmp(&b.target_symbol))
}

/// Narrow by `min_rung`, compute pre-filter [`AccessAccounting`], apply any
/// requested `modes` filter, sort deterministically, and apply token budgeting.
pub(super) fn build_access_response(
    edges: Vec<ResolvedEdge>,
    modes: Option<&[AccessMode]>,
    min_rung: Option<Rung>,
    token_budget: u32,
    cap_truncated: bool,
) -> Response<ResolvedEdge> {
    let (mut edges, rungs) = crate::rung::narrow(edges, min_rung);

    let mut accounting = AccessAccounting {
        truncated: cap_truncated,
        ..AccessAccounting::default()
    };

    for edge in &mut edges {
        let mode = effective_access_mode(edge);
        edge.access_mode = Some(mode);
        accounting.record(mode);
    }

    let allowed: Option<BTreeSet<AccessMode>> = modes
        .filter(|list| !list.is_empty())
        .map(|list| list.iter().copied().collect());

    if let Some(allowed) = allowed {
        let before = edges.len();
        edges.retain(|edge| allowed.contains(&effective_access_mode(edge)));
        accounting.filtered_out = before.saturating_sub(edges.len());
    }

    edges.sort_by(access_order);

    let mut response = budget_take(edges, token_budget, |_| EDGE_TOKENS);
    accounting.sites_omitted = response.hidden as usize;
    response.rungs = Some(rungs);
    response.access_accounting = Some(accounting);

    if cap_truncated {
        let cap_note = format!(
            "access scan stopped at cap ({MAX_ACCESS_EDGES} edges); additional access sites were not examined"
        );
        response.walk_incomplete =
            devmap_analyze::combine_reasons(response.walk_incomplete.take(), Some(cap_note));
    }

    response
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::model::{AccessDirection, AccessQuery, Budget};
    use crate::{QueryEngine, StoreQueryEngine};
    use devmap_extract::model::{Confidence, EdgeKind};
    use devmap_resolve::model::{Resolution, ResolutionResult};
    use devmap_store::Store;

    fn make_edge(
        src_file: &str,
        src_sym: &str,
        dst_file: &str,
        dst_sym: &str,
        confidence: f32,
        access_mode: Option<AccessMode>,
    ) -> ResolvedEdge {
        let mut edge = ResolvedEdge::resolved(
            src_file.to_string(),
            dst_file.to_string(),
            src_sym.to_string(),
            dst_sym.to_string(),
            EdgeKind::References,
            Arc::new(Resolution::SameFile {
                target_symbol: dst_sym.to_string(),
                target_file: dst_file.to_string(),
            }),
            None,
        );
        edge.confidence = Confidence(confidence);
        edge.access_mode = access_mode;
        edge
    }

    fn make_access_query(
        target: &str,
        direction: AccessDirection,
        modes: Option<Vec<AccessMode>>,
    ) -> AccessQuery {
        AccessQuery {
            target: target.to_string(),
            direction,
            modes,
            token_budget: Budget::ACCESS,
            min_confidence: 0.0,
            min_rung: None,
        }
    }

    fn resolution_with_edges(edges: Vec<ResolvedEdge>) -> ResolutionResult {
        ResolutionResult {
            edges,
            unresolved: vec![],
            receiver_types: Default::default(),
            reexport_chains: Default::default(),
        }
    }

    #[test]
    fn unrecorded_edges_are_never_coerced_to_read_and_accounting_is_pre_filter() {
        let edges = vec![
            make_edge(
                "a.rs",
                "writer",
                "state.rs",
                "counter",
                0.9,
                Some(AccessMode::Write),
            ),
            make_edge(
                "b.rs",
                "updater",
                "state.rs",
                "counter",
                0.9,
                Some(AccessMode::ReadWrite),
            ),
            make_edge(
                "c.rs",
                "reader",
                "state.rs",
                "counter",
                0.9,
                Some(AccessMode::Read),
            ),
            make_edge("d.rs", "legacy", "state.rs", "counter", 0.9, None),
            make_edge(
                "e.rs",
                "explicit_unrec",
                "state.rs",
                "counter",
                0.9,
                Some(AccessMode::Unrecorded),
            ),
        ];

        // Unfiltered: all 5 present, deterministic order (Write, ReadWrite, Read, Unrecorded x2).
        let resp = build_access_response(edges.clone(), None, None, 10_000, false);
        assert_eq!(resp.total, 5);
        assert_eq!(resp.shown, 5);
        assert_eq!(resp.hidden, 0);
        assert!(!resp.truncated);
        let acct = resp.access_accounting.as_ref().expect("access_accounting");
        assert_eq!(
            acct.read, 1,
            "unrecorded edges must never be counted as read"
        );
        assert_eq!(acct.write, 1);
        assert_eq!(acct.read_write, 1);
        assert_eq!(
            acct.unrecorded, 2,
            "both None and Some(Unrecorded) count as unrecorded"
        );
        assert_eq!(acct.filtered_out, 0);
        assert_eq!(acct.sites_omitted, 0);
        assert!(!acct.truncated);
        assert_eq!(
            resp.items
                .iter()
                .map(|e| e.source_symbol.as_str())
                .collect::<Vec<_>>(),
            vec!["writer", "updater", "reader", "legacy", "explicit_unrec"]
        );
        // Every returned item carries its resolved effective access_mode.
        assert_eq!(resp.items[3].access_mode, Some(AccessMode::Unrecorded));

        // Filtered to write + read_write: pre-filter counts remain unchanged, filtered_out == 3.
        let filtered = build_access_response(
            edges,
            Some(&[AccessMode::Write, AccessMode::ReadWrite]),
            None,
            10_000,
            false,
        );
        assert_eq!(filtered.total, 2);
        assert_eq!(filtered.shown, 2);
        assert_eq!(filtered.hidden, 0);
        let facct = filtered
            .access_accounting
            .as_ref()
            .expect("access_accounting");
        assert_eq!(facct.read, 1);
        assert_eq!(facct.write, 1);
        assert_eq!(facct.read_write, 1);
        assert_eq!(facct.unrecorded, 2);
        assert_eq!(facct.filtered_out, 3);
        assert_eq!(facct.sites_omitted, 0);
        assert_eq!(
            filtered
                .items
                .iter()
                .map(|e| e.source_symbol.as_str())
                .collect::<Vec<_>>(),
            vec!["writer", "updater"]
        );
    }

    #[test]
    fn tight_budget_and_cap_truncation_report_honest_accounting() {
        let edges = vec![
            make_edge("a.rs", "s1", "t.rs", "x", 0.9, Some(AccessMode::Write)),
            make_edge("b.rs", "s2", "t.rs", "x", 0.8, Some(AccessMode::Read)),
            make_edge("c.rs", "s3", "t.rs", "x", 0.7, None),
        ];

        // Budget large enough for 1 edge (EDGE_TOKENS = 20) but not 2.
        let resp = build_access_response(edges, None, None, EDGE_TOKENS, true);
        assert_eq!(resp.shown, 1);
        assert_eq!(resp.hidden, 2);
        assert_eq!(resp.shown + resp.hidden, resp.total);
        assert!(resp.truncated);
        let acct = resp.access_accounting.as_ref().expect("access_accounting");
        assert_eq!(acct.sites_omitted, 2);
        assert!(acct.truncated);
        assert!(
            resp.walk_incomplete
                .as_deref()
                .is_some_and(|s| s.contains("access scan stopped at cap")),
            "cap truncation must set walk_incomplete"
        );
    }

    #[test]
    fn additive_fields_omit_when_none_for_backward_compatibility() {
        let legacy_edge = make_edge("a.rs", "f", "b.rs", "g", 0.9, None);
        let edge_json = serde_json::to_value(&legacy_edge).expect("serialize edge");
        assert!(
            edge_json.get("access_mode").is_none(),
            "access_mode: None must be omitted from JSON"
        );

        let mut empty_resp: Response<ResolvedEdge> = budget_take(Vec::new(), 1000, |_| EDGE_TOKENS);
        empty_resp.access_accounting = None;
        let resp_json = serde_json::to_value(&empty_resp).expect("serialize response");
        assert!(
            resp_json.get("access_accounting").is_none(),
            "access_accounting: None must be omitted from JSON"
        );
    }

    #[cfg(feature = "parse")]
    #[test]
    fn in_memory_engine_supports_targets_accessors_and_both() {
        let extractions = vec![devmap_extract::extract_file(
            "app.py",
            "def caller():\n    return middle()\n\ndef middle():\n    return callee()\n\ndef callee():\n    return 1\n",
        )];
        let resolution = resolution_with_edges(vec![
            make_edge(
                "app.py",
                "caller",
                "app.py",
                "middle",
                0.9,
                Some(AccessMode::Write),
            ),
            make_edge(
                "app.py",
                "middle",
                "app.py",
                "callee",
                0.85,
                Some(AccessMode::Read),
            ),
        ]);

        let engine = QueryEngine::new(&extractions, &resolution);
        let both = engine.accesses(make_access_query("middle", AccessDirection::Both, None));
        assert_eq!(both.direction, AccessDirection::Both);
        let t = both.targets.as_ref().expect("targets present");
        let a = both.accessors.as_ref().expect("accessors present");
        assert_eq!(t.items.len(), 1);
        assert_eq!(t.items[0].target_symbol, "callee");
        assert_eq!(t.access_accounting.as_ref().unwrap().read, 1);
        assert_eq!(a.items.len(), 1);
        assert_eq!(a.items[0].source_symbol, "caller");
        assert_eq!(a.access_accounting.as_ref().unwrap().write, 1);

        let only_targets =
            engine.accesses(make_access_query("middle", AccessDirection::Targets, None));
        assert!(only_targets.targets.is_some());
        assert!(only_targets.accessors.is_none());

        let only_accessors = engine.accesses(make_access_query(
            "middle",
            AccessDirection::Accessors,
            None,
        ));
        assert!(only_accessors.targets.is_none());
        assert!(only_accessors.accessors.is_some());
    }

    #[cfg(feature = "parse")]
    #[test]
    fn store_engine_accesses_reads_single_generation_and_classifies_legacy_edges_unrecorded() {
        let extractions = vec![devmap_extract::extract_file(
            "app.py",
            "def top():\n    return middle()\n\ndef middle():\n    return leaf()\n\ndef leaf():\n    return 1\n",
        )];
        let resolution = resolution_with_edges(vec![
            make_edge("app.py", "top", "app.py", "middle", 0.9, None),
            make_edge("app.py", "middle", "app.py", "leaf", 0.9, None),
        ]);
        let analysis = devmap_analyze::analyze(&extractions, &resolution);
        let store = Store::open_in_memory().expect("open in-memory store");
        store
            .save_generation(&extractions, &resolution, &analysis)
            .expect("save generation");

        let engine = StoreQueryEngine::new(&store);
        let result = engine
            .accesses(make_access_query("middle", AccessDirection::Both, None))
            .expect("store accesses");

        let targets = result.targets.as_ref().expect("targets envelope");
        let accessors = result.accessors.as_ref().expect("accessors envelope");
        assert_eq!(targets.items.len(), 1);
        assert_eq!(targets.items[0].target_symbol, "leaf");
        assert_eq!(accessors.items.len(), 1);
        assert_eq!(accessors.items[0].source_symbol, "top");

        // Persisted edges without explicit access_mode must be classified as unrecorded, never read.
        let t_acct = targets.access_accounting.as_ref().unwrap();
        assert_eq!(t_acct.read, 0);
        assert_eq!(t_acct.unrecorded, 1);
        let a_acct = accessors.access_accounting.as_ref().unwrap();
        assert_eq!(a_acct.read, 0);
        assert_eq!(a_acct.unrecorded, 1);

        // Filtering to write on unrecorded edges returns 0 items while preserving unrecorded count.
        let filtered = engine
            .accesses(make_access_query(
                "middle",
                AccessDirection::Both,
                Some(vec![AccessMode::Write]),
            ))
            .expect("filtered store accesses");
        let ft = filtered.targets.as_ref().unwrap();
        assert_eq!(ft.items.len(), 0);
        assert_eq!(ft.access_accounting.as_ref().unwrap().unrecorded, 1);
        assert_eq!(ft.access_accounting.as_ref().unwrap().filtered_out, 1);
    }
}
