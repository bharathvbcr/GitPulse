use super::*;
use devmap_extract::extract_file;
use devmap_resolve::Resolver;

/// Every `EdgeKind`, so a variant added to the enum cannot slip past the
/// two spellings below without failing here.
///
/// `edge_kind_name`'s own `match` has no wildcard arm, so a new variant is
/// a compile error there; this array is what stops a new variant from being
/// *added to the enum and to that match* while going untested. The length
/// assertion below is what stops the array itself from silently shrinking.
const ALL_EDGE_KINDS: [EdgeKind; 15] = [
    EdgeKind::Imports,
    EdgeKind::Calls,
    EdgeKind::Contains,
    EdgeKind::Defines,
    EdgeKind::Instantiates,
    EdgeKind::Extends,
    EdgeKind::Implements,
    EdgeKind::SubscribesTo,
    EdgeKind::HandlesRoute,
    EdgeKind::Registers,
    EdgeKind::WiredTo,
    EdgeKind::MemberOf,
    EdgeKind::DependsOn,
    EdgeKind::TaintFlow,
    EdgeKind::References,
];

/// `edge_kind_name` must spell a kind exactly as `traverse_graph` records
/// it, and exactly as `stored_edge_to_resolved` parses it back.
///
/// This is load-bearing, not cosmetic. `traversed_resolution_edges` selects
/// the walk's edges out of the generation by comparing
/// `edge_kind_name(kind)` against the `format!("{:?}", kind)` string
/// `traverse_graph` put in `EdgeIdentity::edge_kind`. If those two ever
/// disagree for one variant, every edge of that kind silently fails the
/// membership test and `impact` reports "no callers" — a positive claim
/// produced by a comparison that never matched, which is exactly the
/// failure mode this codebase treats as worse than an empty answer. There
/// is no output to observe it in: the answer is well-formed and wrong.
///
/// Three spellings are tied together here — the `Debug` derive, the
/// `edge_kind_name` table, and the store's string parser — so no two of
/// them can drift apart unnoticed.
#[test]
fn edge_kind_name_is_the_spelling_traverse_graph_records() {
    let mut seen = std::collections::BTreeSet::new();
    for kind in ALL_EDGE_KINDS {
        let name = edge_kind_name(kind);
        assert_eq!(
            name,
            format!("{kind:?}"),
            "edge_kind_name disagrees with the Debug spelling traverse_graph \
                 records in EdgeIdentity::edge_kind; traversed_resolution_edges \
                 would drop every {kind:?} edge and report an empty blast radius"
        );
        let round_tripped = stored_edge_to_resolved(StoredEdge {
            source_file: "a.py".to_string(),
            target_file: "b.py".to_string(),
            source_symbol: "a.py::from".to_string(),
            target_symbol: "b.py::to".to_string(),
            edge_kind: name.to_string(),
            confidence: 1.0,
            resolution: None,
        })
        .expect("the store must parse back the name this table emits");
        assert_eq!(
            round_tripped.edge_kind, kind,
            "the store parses {name:?} as a different kind than it names"
        );
        assert!(seen.insert(name), "two kinds share the name {name:?}");
    }
    assert_eq!(
        seen.len(),
        ALL_EDGE_KINDS.len(),
        "the kind table must hold one distinct name per variant"
    );
    assert_eq!(ALL_EDGE_KINDS.len(), 15, "a variant was added or removed");
}

/// A symbol too large for the budget is returned capped, and says so.
///
/// The whole point: a hit costs `len / 4 + 20` tokens against a 2,000-token
/// default, so one 8 KB function was unreturnable — the packer dropped it
/// and `DevMapClient._budgeted` would reject it even if the packer had not.
/// The cap must leave the hit inside the budget *and* record what it
/// dropped, because `source_span` is contractually the verbatim body.
#[test]
fn an_oversized_source_span_is_capped_within_budget_and_reports_the_omission() {
    let budget = 2_000u32;
    let huge = "x".repeat(40_000);
    let (capped, omitted) = cap_source_span(huge.clone(), budget);

    let cost = (capped.len() as u32) / BYTES_PER_TOKEN + SEARCH_HIT_OVERHEAD_TOKENS;
    assert!(
        cost <= budget,
        "capped hit still costs {cost} tokens against a {budget} budget"
    );
    let omitted = omitted.expect("a capped span must report what it dropped");
    assert_eq!(
        capped.len() as u32 + omitted,
        huge.len() as u32,
        "kept + omitted must account for every byte of the original"
    );
}

/// A span that already fits is returned untouched and unmarked.
///
/// `source_span_omitted_bytes` must mean "this was capped" and nothing
/// else; a `Some(0)` on every hit would make the signal useless.
#[test]
fn a_span_within_budget_is_left_verbatim() {
    let small = "def f():\n    return 1\n".to_string();
    let (kept, omitted) = cap_source_span(small.clone(), 2_000);
    assert_eq!(kept, small);
    assert_eq!(omitted, None);
}

/// Capping never splits a UTF-8 codepoint.
///
/// `String::truncate` panics on a non-boundary index, so a source file with
/// non-ASCII in a comment or string literal would crash the query rather
/// than answer it.
#[test]
fn capping_a_span_full_of_multibyte_characters_does_not_panic() {
    // 4-byte codepoints, so most byte offsets are not char boundaries.
    let emoji_source = "🦀".repeat(4_000);
    let (capped, omitted) = cap_source_span(emoji_source.clone(), 200);
    assert!(capped.len() < emoji_source.len());
    assert!(omitted.is_some());
    // Round-trips as valid UTF-8 precisely because it stopped on a boundary.
    assert!(capped.chars().all(|c| c == '🦀'));
}

fn path_edge(source: &str, target: &str, confidence: f32) -> ResolvedEdge {
    ResolvedEdge {
        source_file: format!("{source}.py"),
        target_file: format!("{target}.py"),
        source_symbol: source.to_string(),
        target_symbol: target.to_string(),
        edge_kind: EdgeKind::Calls,
        confidence: Confidence(confidence),
        resolution: None,
        details: None,
        evidence: None,
        access_mode: None,
    }
}

/// A depth-capped walk must not be reported as proof that no path exists.
///
/// `shortest_path` returned a bare `Option`, so "the frontier was pruned at
/// `max_depth`", "the node cap stopped the walk", "the budget was zero" and
/// "the reachable set really does not contain the target" were one value.
/// `trace_between` then stated the strongest of those as fact —
/// `no indexed path from {from} to {to}` — and an agent concluded two
/// symbols were unrelated when the path was simply longer than `--depth`.
#[test]
fn a_depth_capped_trace_is_not_reported_as_proof_that_no_path_exists() {
    // a -> b -> c -> d is three hops; ask for two.
    let chain = vec![
        path_edge("a", "b", 0.9),
        path_edge("b", "c", 0.9),
        path_edge("c", "d", 0.9),
    ];
    match shortest_path(&chain, "a", "d", 2, 5_000, &Cancel::new()).expect("uncancelled") {
        PathSearch::Exhausted { depth_capped, .. } => {
            assert!(depth_capped, "the depth cap is what stopped this walk");
        }
        other => panic!("a depth-capped walk must report Exhausted, got {other:?}"),
    }

    // With the same graph and enough depth, the answer is the path.
    match shortest_path(&chain, "a", "d", 3, 5_000, &Cancel::new()).expect("uncancelled") {
        PathSearch::Found(path) => assert_eq!(path.len(), 3),
        other => panic!("the path is reachable at depth 3, got {other:?}"),
    }

    // A target that genuinely is not in the reachable set is NoPath, and
    // must stay distinguishable from the capped case above.
    let disjoint = vec![path_edge("a", "b", 0.9), path_edge("y", "z", 0.9)];
    match shortest_path(&disjoint, "a", "z", 64, 5_000, &Cancel::new()).expect("uncancelled") {
        PathSearch::NoPath => {}
        other => panic!("an exhausted reachable set is NoPath, got {other:?}"),
    }

    // The node cap is its own reason, not the depth cap's.
    match shortest_path(&chain, "a", "d", 64, 1, &Cancel::new()).expect("uncancelled") {
        PathSearch::Exhausted { node_capped, .. } => {
            assert!(node_capped, "the node cap is what stopped this walk");
        }
        other => panic!("a node-capped walk must report Exhausted, got {other:?}"),
    }
}

#[test]
fn scoped_trace_is_shortest_bounded_and_deterministic() {
    let edges = vec![
        path_edge("a", "b", 0.7),
        path_edge("b", "d", 0.7),
        path_edge("a", "c", 0.9),
        path_edge("c", "d", 0.9),
        path_edge("d", "a", 1.0),
    ];
    let PathSearch::Found(path) =
        shortest_path(&edges, "a", "d", 2, 5_000, &Cancel::new()).expect("uncancelled")
    else {
        panic!("two-hop path");
    };
    assert_eq!(
        path.iter()
            .map(|edge| edge.target_symbol.as_str())
            .collect::<Vec<_>>(),
        ["c", "d"]
    );
    assert!(
        matches!(
            shortest_path(&edges, "a", "d", 1, 5_000, &Cancel::new()).expect("uncancelled"),
            PathSearch::Exhausted {
                depth_capped: true,
                ..
            }
        ),
        "depth 1 cannot reach a two-hop target, and that is a cap, not a fact \
             about the graph"
    );

    let mut with_direct = edges;
    with_direct.push(path_edge("a", "d", 0.1));
    let PathSearch::Found(path) =
        shortest_path(&with_direct, "a", "d", 2, 5_000, &Cancel::new()).expect("uncancelled")
    else {
        panic!("direct path");
    };
    assert_eq!(
        path.len(),
        1,
        "edge count, not confidence, defines shortest"
    );
    assert_eq!(path[0].target_symbol, "d");
}

/// A scoped trace over a real-sized graph must finish in a moment.
///
/// The search rescanned *every* edge for every node it dequeued and cloned
/// the whole path vector once per edge, so the cost was
/// `frontier × edges`. This fixture is shaped to reach both production
/// bounds at once — 64 levels deep (`max_depth`) and just under the
/// 5,000-node frontier (`max_nodes`) — across ~20,000 edges, which is
/// 4,900 × 19,656 ≈ 96 million string comparisons. Measured pre-fix: 5.9 s.
/// An adjacency index built once, plus parent pointers instead of path
/// clones, makes the walk linear in the edges: ~40 ms.
///
/// One second is deliberately loose — it must not flake on a loaded machine
/// — and still an order of magnitude below the behaviour it guards against.
#[test]
fn a_scoped_trace_over_twenty_thousand_edges_finishes_promptly() {
    const LEVELS: usize = 64;
    const WIDTH: usize = 78;
    const FANOUT: usize = 4;

    // A layered DAG: every node points at four nodes one level down. Wide
    // enough to fill the frontier, shallow enough that the depth bound
    // never cuts the walk short, and acyclic so the node count is exact.
    let mut edges = Vec::with_capacity((LEVELS - 1) * WIDTH * FANOUT);
    for level in 0..LEVELS - 1 {
        for column in 0..WIDTH {
            for step in 0..FANOUT {
                let next = (column * FANOUT + step) % WIDTH;
                edges.push(path_edge(
                    &format!("L{level:02}W{column:03}"),
                    &format!("L{:02}W{next:03}", level + 1),
                    0.9,
                ));
            }
        }
    }
    assert_eq!(edges.len(), (LEVELS - 1) * WIDTH * FANOUT);

    // A destination no node carries, so the search must exhaust the
    // frontier instead of returning on an early hit.
    let started = std::time::Instant::now();
    let found = shortest_path(
        &edges,
        "L00W000",
        "absent_destination",
        LEVELS,
        5_000,
        &Cancel::new(),
    )
    .expect("uncancelled");
    let elapsed = started.elapsed();

    assert!(
        !matches!(found, PathSearch::Found(_)),
        "the destination is not in the graph, got {found:?}"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(1),
        "exhausting a {}-edge graph took {elapsed:?}; the search is rescanning \
             every edge per dequeued node",
        edges.len()
    );
}

/// The index must not change which path is returned. Same fixture as
/// `scoped_trace_is_shortest_bounded_and_deterministic`, asserted across
/// repeated runs so a map iteration order could not make it wobble.
#[test]
fn the_scoped_trace_path_is_identical_across_runs() {
    let edges = vec![
        path_edge("a", "b", 0.7),
        path_edge("b", "d", 0.7),
        path_edge("a", "c", 0.9),
        path_edge("c", "d", 0.9),
        path_edge("d", "a", 1.0),
    ];
    let PathSearch::Found(first) =
        shortest_path(&edges, "a", "d", 2, 5_000, &Cancel::new()).expect("uncancelled")
    else {
        panic!("two-hop path");
    };
    for _ in 0..8 {
        let PathSearch::Found(again) =
            shortest_path(&edges, "a", "d", 2, 5_000, &Cancel::new()).expect("uncancelled")
        else {
            panic!("two-hop path");
        };
        assert_eq!(
            again
                .iter()
                .map(|edge| (edge.source_symbol.clone(), edge.target_symbol.clone()))
                .collect::<Vec<_>>(),
            first
                .iter()
                .map(|edge| (edge.source_symbol.clone(), edge.target_symbol.clone()))
                .collect::<Vec<_>>(),
            "the scoped trace answered differently on a repeat run"
        );
    }
}

/// Semantic search must not read the whole corpus to answer with a page of
/// it.
///
/// `explore` opens one file per definition it returns, not per candidate.
///
/// The candidate pool is `budget_page_size(definition_budget)` rows — 100
/// at the default 8,000-token budget — and a `SymbolHit` is what reads a
/// file. Materialising the pool and cutting it to `limit` afterwards would
/// open a hundred files to keep three, which is the amplification
/// `search_semantic` was repaired for. The ranking runs on the stored rows,
/// which already carry both names it scores.
#[test]
fn explore_reads_one_file_per_definition_it_returns_not_per_candidate() {
    use devmap_analyze::analyze;
    use devmap_store::Store;

    const SYMBOLS: usize = 200;
    const LIMIT: usize = 3;

    let mut source = String::new();
    for index in 0..SYMBOLS {
        source.push_str(&format!("def widget_{index:04}():\n    return {index}\n"));
    }
    let ext = extract_file("things.py", &source);
    let mut resolver = Resolver::new();
    resolver.index_extractions(std::slice::from_ref(&ext));
    let resolution = resolver.resolve_all(std::slice::from_ref(&ext)).unwrap();
    let analysis = analyze(std::slice::from_ref(&ext), &resolution);
    let store = Store::open_in_memory().unwrap();
    store
        .save_generation(std::slice::from_ref(&ext), &resolution, &analysis)
        .unwrap();

    SOURCE_SPAN_READS.with(|reads| reads.set(0));
    let report = StoreQueryEngine::new(&store)
        .explore("widget", LIMIT, 8_000, 0.0, 1)
        .expect("explore");
    let reads = SOURCE_SPAN_READS.with(|reads| reads.get());

    assert_eq!(
        report.definitions.total, SYMBOLS as u32,
        "every match must still be counted in `total`"
    );
    assert!(
        report.definitions.shown <= LIMIT as u32,
        "the limit must bound what is returned, got {}",
        report.definitions.shown
    );
    assert!(
        reads <= LIMIT,
        "explore opened {reads} files to return {} definitions",
        report.definitions.shown
    );
}

/// Every scored symbol was materialised into a `SymbolHit` — one
/// `read_to_string` each — and only then handed to the budget, so a query
/// matching a common term opened every file it matched in order to throw
/// almost all of them away. Scoring already yields a ranked list, so the
/// bound is the same page size keyword search uses: a hit costs at least
/// `SEARCH_HIT_OVERHEAD_TOKENS`, so no more than `budget / overhead` of them
/// can ever be shown.
#[test]
fn semantic_search_reads_only_as_many_files_as_the_budget_could_show() {
    use devmap_analyze::analyze;
    use devmap_store::Store;

    const SYMBOLS: usize = 500;
    const BUDGET: u32 = 200;

    let mut source = String::new();
    for index in 0..SYMBOLS {
        // `widget_NNNN` tokenizes to `widget` + `NNNN`, so every symbol
        // shares the query's single term and the whole corpus scores.
        source.push_str(&format!("def widget_{index:04}():\n    return {index}\n"));
    }
    let ext = extract_file("things.py", &source);
    let mut resolver = Resolver::new();
    resolver.index_extractions(std::slice::from_ref(&ext));
    let resolution = resolver.resolve_all(std::slice::from_ref(&ext)).unwrap();
    let analysis = analyze(std::slice::from_ref(&ext), &resolution);
    let store = Store::open_in_memory().unwrap();
    store
        .save_generation(std::slice::from_ref(&ext), &resolution, &analysis)
        .unwrap();

    SOURCE_SPAN_READS.with(|reads| reads.set(0));
    let response = StoreQueryEngine::new(&store)
        .search_semantic("widget", BUDGET)
        .expect("semantic search");
    let reads = SOURCE_SPAN_READS.with(|reads| reads.get());

    assert_eq!(
        response.total, SYMBOLS as u32,
        "every scored symbol must still be counted in `total`"
    );
    assert!(
        response.shown > 0,
        "a {BUDGET}-token budget must show something"
    );
    assert!(
        response.truncated && response.hidden == response.total - response.shown,
        "the withheld matches must be reported: shown={} hidden={} total={}",
        response.shown,
        response.hidden,
        response.total
    );

    let ceiling = (BUDGET / SEARCH_HIT_OVERHEAD_TOKENS) as usize + 1;
    assert!(
        reads <= ceiling,
        "scored {SYMBOLS} symbols and read {reads} files for a budget that can \
             show at most {ceiling}"
    );
    assert!(
        reads >= response.shown as usize,
        "every shown hit needs its source read: reads={reads} shown={}",
        response.shown
    );
}

/// Widening the candidate pool must cost string comparisons, not file
/// reads.
///
/// Keyword search now draws `SEARCH_RANK_OVERSAMPLE` times the page from
/// the store so its ranking is not confined to what bm25 liked. That is
/// only free because ranking runs on the stored row and the cut to
/// `budget_page_size` happens *before* anything is materialised. Score the
/// pool after building the hits instead — the obvious refactor — and this
/// query opens ten times as many files to discard nine tenths of them.
#[test]
fn keyword_search_reads_only_as_many_files_as_the_budget_could_show() {
    use devmap_analyze::analyze;
    use devmap_store::Store;

    const SYMBOLS: usize = 500;
    const BUDGET: u32 = 200;

    let mut source = String::new();
    for index in 0..SYMBOLS {
        source.push_str(&format!("def widget_{index:04}():\n    return {index}\n"));
    }
    let ext = extract_file("things.py", &source);
    let mut resolver = Resolver::new();
    resolver.index_extractions(std::slice::from_ref(&ext));
    let resolution = resolver.resolve_all(std::slice::from_ref(&ext)).unwrap();
    let analysis = analyze(std::slice::from_ref(&ext), &resolution);
    let store = Store::open_in_memory().unwrap();
    store
        .save_generation(std::slice::from_ref(&ext), &resolution, &analysis)
        .unwrap();

    let pool = search_rank_pool_size(BUDGET);
    assert!(
        pool > budget_page_size(BUDGET),
        "the point of the pool is that it is wider than the page"
    );

    SOURCE_SPAN_READS.with(|reads| reads.set(0));
    let response = StoreQueryEngine::new(&store)
        .search(Request {
            query: "widget".to_string(),
            token_budget: BUDGET,
            min_confidence: 0.0,
            max_depth: 1,
        })
        .expect("keyword search");
    let reads = SOURCE_SPAN_READS.with(|reads| reads.get());

    assert_eq!(response.total, SYMBOLS as u32);
    assert!(response.shown > 0);
    assert!(
        reads <= budget_page_size(BUDGET),
        "ranked a pool of {pool} and read {reads} files for a page of {}",
        budget_page_size(BUDGET)
    );
    assert!(
        reads >= response.shown as usize,
        "every shown hit needs its source read: reads={reads} shown={}",
        response.shown
    );
}

#[test]
fn scoped_trace_budget_never_returns_a_misleading_prefix() {
    let path = vec![path_edge("a", "b", 1.0), path_edge("b", "c", 1.0)];
    let response = atomic_budget_take(path, 25, |_| 25);
    assert!(response.items.is_empty());
    assert_eq!(response.total, 2);
    assert_eq!(response.hidden, 2);
    assert!(response.truncated);
    assert_eq!(response.tokens_used, 0);
}

/// AUDIT G24: a budget-truncated caller list drops the noisy edges first.
///
/// The Python `query_symbol` ignored edge confidence, so a name collision's
/// ambiguous fan-out filled the 50 caller slots and pushed the proven callers
/// off the page. Here the ambiguous edges are *inserted first* and outnumber the
/// confident ones, so only an explicit confidence-descending order puts the
/// proven callers inside a four-item budget.
fn confidence_fixture() -> ResolutionResult {
    let mut resolution = Resolver::new()
        .resolve_all(&[])
        .expect("an empty resolution");
    let mut edges: Vec<ResolvedEdge> = (0..8)
        .map(|index| path_edge(&format!("ambiguous_{index}"), "hub", 0.3))
        .collect();
    edges.extend((0..4).map(|index| path_edge(&format!("proven_{index}"), "hub", 1.0)));
    resolution.edges = edges;
    resolution
}

fn assert_proven_callers_fill_the_page(
    confidences: &[f32],
    total: u32,
    shown: u32,
    truncated: bool,
) {
    assert_eq!(total, 12, "every caller is counted before truncation");
    assert_eq!(shown, 4, "a 100-token budget at 25 per edge holds four");
    assert!(
        truncated,
        "eight callers did not fit, and the answer says so"
    );
    assert!(
        confidences.iter().all(|confidence| *confidence == 1.0),
        "truncation kept an ambiguous caller over a proven one: {confidences:?}"
    );
}

#[test]
fn g24_a_truncated_caller_list_keeps_the_proven_callers_over_ambiguous_ones() {
    let resolution = confidence_fixture();
    let engine = QueryEngine::new(&[], &resolution);
    let response = engine.impact(Request {
        query: "hub".to_string(),
        token_budget: 100,
        min_confidence: 0.0,
        max_depth: 1,
    });
    let confidences: Vec<f32> = response
        .items
        .iter()
        .map(|edge| edge.confidence.0)
        .collect();
    assert_proven_callers_fill_the_page(
        &confidences,
        response.total,
        response.shown,
        response.truncated,
    );
}

#[test]
fn g24_the_store_engine_truncates_callers_in_the_same_order() {
    let resolution = confidence_fixture();
    let analysis = devmap_analyze::analyze(&[], &resolution);
    let store = Store::open_in_memory().unwrap();
    store.save_generation(&[], &resolution, &analysis).unwrap();
    let response = StoreQueryEngine::new(&store)
        .impact(Request {
            query: "hub".to_string(),
            token_budget: 100,
            min_confidence: 0.0,
            max_depth: 1,
        })
        .expect("impact over the stored edges");
    let confidences: Vec<f32> = response
        .items
        .iter()
        .map(|edge| edge.confidence.0)
        .collect();
    assert_proven_callers_fill_the_page(
        &confidences,
        response.total,
        response.shown,
        response.truncated,
    );
}

#[test]
fn access_modes_filter_accounts_unrecorded_separately_and_preserves_back_compat() {
    use devmap_resolve::model::AccessMode;

    let ref_edge = |source: &str, target: &str| ResolvedEdge {
        source_file: format!("{source}.py"),
        target_file: format!("{target}.py"),
        source_symbol: format!("{source}.py::{source}"),
        target_symbol: format!("{target}.py::{target}"),
        edge_kind: EdgeKind::References,
        confidence: Confidence::DETERMINISTIC,
        resolution: None,
        details: None,
        evidence: None,
        access_mode: None,
    };
    let call_edge = |source: &str, target: &str| ResolvedEdge {
        source_file: format!("{source}.py"),
        target_file: format!("{target}.py"),
        source_symbol: format!("{source}.py::{source}"),
        target_symbol: format!("{target}.py::{target}"),
        edge_kind: EdgeKind::Calls,
        confidence: Confidence::DETERMINISTIC,
        resolution: None,
        details: None,
        evidence: None,
        access_mode: None,
    };

    let resolution = ResolutionResult {
        edges: vec![
            ref_edge("reader", "hub"),
            call_edge("caller", "hub"),
            ref_edge("hub", "state"),
            call_edge("hub", "callee"),
        ],
        receiver_types: BTreeMap::new(),
        reexport_chains: BTreeMap::new(),
        unresolved: Vec::new(),
    };
    let analysis = devmap_analyze::analyze(&[], &resolution);
    let store = Store::open_in_memory().unwrap();
    store.save_generation(&[], &resolution, &analysis).unwrap();
    let engine = StoreQueryEngine::new(&store);

    let req = || Request {
        query: "hub.py::hub".to_string(),
        token_budget: 4_000,
        min_confidence: 0.0,
        max_depth: 1,
    };

    // 1. Omitting access_modes is byte-compatible: no access_accounting and no access_mode field.
    let plain_impact = engine.impact(req()).unwrap();
    let none_impact = engine.impact_at_rung(req(), None, None).unwrap();
    let plain_json = serde_json::to_value(&plain_impact).unwrap();
    let none_json = serde_json::to_value(&none_impact).unwrap();
    assert_eq!(plain_json, none_json);
    assert!(plain_json.get("access_accounting").is_none());
    for item in plain_json["items"].as_array().unwrap() {
        assert!(item.get("access_mode").is_none());
    }

    // 2. Filtering for `read` on impact must NOT treat unrecorded References edges as `read`.
    let read_impact = engine
        .impact_at_rung(req(), None, Some(&[AccessMode::Read]))
        .unwrap();
    assert_eq!(read_impact.shown + read_impact.hidden, read_impact.total);
    assert!(
        read_impact
            .items
            .iter()
            .all(|e| e.edge_kind != EdgeKind::References),
        "unrecorded references must never leak into a read-only filter"
    );
    let acc = read_impact
        .access_accounting
        .as_ref()
        .expect("access_accounting must be attached when access_modes is active");
    assert_eq!(acc.read, 0);
    assert_eq!(acc.write, 0);
    assert_eq!(acc.read_write, 0);
    assert_eq!(acc.unrecorded, 1);
    assert_eq!(acc.filtered_out, 2);
    assert!(!acc.truncated);
    assert!(
        read_impact
            .walk_incomplete
            .as_deref()
            .is_some_and(|w| w.contains("unrecorded")),
        "unrecorded sites must propagate into walk_incomplete: {:?}",
        read_impact.walk_incomplete
    );

    // 3. Filtering for `unrecorded` keeps the unrecorded reference edge and annotates access_mode.
    let unrec_deps = engine
        .dependencies_at_rung(req(), None, Some(&[AccessMode::Unrecorded]))
        .unwrap();
    assert_eq!(unrec_deps.shown + unrec_deps.hidden, unrec_deps.total);
    let ref_items: Vec<_> = unrec_deps
        .items
        .iter()
        .filter(|e| e.edge_kind == EdgeKind::References)
        .collect();
    assert_eq!(ref_items.len(), 1);
    assert_eq!(ref_items[0].access_mode, Some(AccessMode::Unrecorded));
    let deps_acc = unrec_deps
        .access_accounting
        .as_ref()
        .expect("deps access_accounting");
    assert_eq!(deps_acc.unrecorded, 1);
    assert_eq!(deps_acc.filtered_out, 1);

    // 4. neighbors_at_rung applies access_modes symmetrically to both callers and callees.
    let targets = vec!["hub.py::hub".to_string()];
    let neighbors = engine
        .neighbors_at_rung(&targets, 4_000, 0.0, 1, None, Some(&[AccessMode::Read]))
        .unwrap();
    assert_eq!(neighbors.len(), 1);
    for side in [&neighbors[0].callers, &neighbors[0].callees] {
        assert_eq!(side.shown + side.hidden, side.total);
        assert!(side
            .items
            .iter()
            .all(|e| e.edge_kind != EdgeKind::References));
        let side_acc = side
            .access_accounting
            .as_ref()
            .expect("neighbors side must carry access_accounting");
        assert_eq!(side_acc.unrecorded, 1);
        assert_eq!(side_acc.filtered_out, 2);
        assert!(side
            .walk_incomplete
            .as_deref()
            .is_some_and(|w| w.contains("unrecorded")));
    }
}

#[test]
fn trace_between_refuses_whitespace_only_endpoints() {
    let resolution = devmap_resolve::ResolutionResult {
        edges: vec![path_edge("a.py::alpha", "a.py::beta", 1.0)],
        receiver_types: BTreeMap::new(),
        reexport_chains: BTreeMap::new(),
        unresolved: Vec::new(),
    };
    let analysis = devmap_analyze::analyze(&[], &resolution);
    let store = Store::open_in_memory().unwrap();
    store.save_generation(&[], &resolution, &analysis).unwrap();

    let engine = StoreQueryEngine::new(&store);
    for (from, to) in [
        ("   ", "a.py::beta"),
        ("a.py::alpha", " \t\n "),
        ("  ", "  "),
    ] {
        let resp = engine
            .trace_between(Request {
                query: (from.to_string(), to.to_string()),
                token_budget: 2_000,
                min_confidence: 0.0,
                max_depth: 3,
            })
            .unwrap();
        match resp.resolution {
            ResolutionAvailability::Unavailable { reason } => {
                assert!(
                    reason.contains("scoped trace endpoints must not be empty"),
                    "unexpected reason for ({from:?}, {to:?}): {reason}"
                );
            }
            other => panic!(
                "expected Unavailable for whitespace endpoints ({from:?}, {to:?}), got {other:?}"
            ),
        }
    }
}

fn qualified_call_edge(source: &str, target: &str, confidence: f32) -> ResolvedEdge {
    let source_file = source.split_once("::").map_or(source, |(f, _)| f);
    let target_file = target.split_once("::").map_or(target, |(f, _)| f);
    ResolvedEdge {
        source_file: source_file.to_string(),
        target_file: target_file.to_string(),
        source_symbol: source.to_string(),
        target_symbol: target.to_string(),
        edge_kind: EdgeKind::Calls,
        confidence: Confidence(confidence),
        resolution: None,
        details: None,
        evidence: None,
        access_mode: None,
    }
}

/// Depth-2 edges sitting in alphabetically earlier files must not crowd out
/// direct depth-1 callers under `DEFAULT_TOKEN_BUDGET = 2_000` (80-edge cap).
#[test]
fn impact_keeps_all_depth_1_callers_before_depth_2_edges_under_default_budget() {
    let seed = "mid/hub.rs::hub";
    let mut edges = Vec::new();
    for i in 0..20 {
        edges.push(qualified_call_edge(
            &format!("zzz/direct_{i:02}.rs::d1_{i:02}"),
            seed,
            0.9,
        ));
    }
    let first_direct = "zzz/direct_00.rs::d1_00";
    for i in 0..80 {
        edges.push(qualified_call_edge(
            &format!("aaa/trans_{i:02}.rs::d2_{i:02}"),
            first_direct,
            0.95,
        ));
    }

    let resolution = devmap_resolve::ResolutionResult {
        edges,
        receiver_types: BTreeMap::new(),
        reexport_chains: BTreeMap::new(),
        unresolved: Vec::new(),
    };
    let analysis = devmap_analyze::analyze(&[], &resolution);
    let store = Store::open_in_memory().unwrap();
    store.save_generation(&[], &resolution, &analysis).unwrap();

    let engine = StoreQueryEngine::new(&store);
    let req = Request {
        query: seed.to_string(),
        token_budget: crate::params::DEFAULT_TOKEN_BUDGET,
        min_confidence: 0.0,
        max_depth: 3,
    };
    let resp = engine.impact(req.clone()).unwrap();

    assert!(
        resp.truncated,
        "100 edges must truncate under 2,000-token budget"
    );
    assert_eq!(resp.total, 100);
    assert_eq!(resp.shown, 80);
    assert_eq!(resp.hidden, 20);

    // Every direct depth-1 caller must appear before any depth-2 edge, even
    // though depth-2 edges have higher confidence and alphabetically earlier paths.
    for (idx, edge) in resp.items[..20].iter().enumerate() {
        assert_eq!(
            edge.target_symbol, seed,
            "position {idx} must be a direct depth-1 caller, got {} -> {}",
            edge.source_symbol, edge.target_symbol
        );
    }
    for (idx, edge) in resp.items[20..].iter().enumerate() {
        assert_eq!(
            edge.target_symbol,
            first_direct,
            "position {} must be a depth-2 edge, got {} -> {}",
            idx + 20,
            edge.source_symbol,
            edge.target_symbol
        );
    }

    // Repeated runs over the same generation produce identical ordering.
    let resp_again = engine.impact(req).unwrap();
    fn edge_keys(r: &Response<ResolvedEdge>) -> Vec<(&str, &str)> {
        r.items
            .iter()
            .map(|e| (e.source_symbol.as_str(), e.target_symbol.as_str()))
            .collect()
    }
    assert_eq!(edge_keys(&resp), edge_keys(&resp_again));
}

/// Within each hop depth, edges must remain ordered by
/// `(confidence DESC, source_file ASC, target_file ASC, source_symbol ASC)`.
#[test]
fn impact_orders_edges_within_same_hop_depth_by_confidence_and_paths() {
    let seed = "mid/hub.rs::hub";
    let edges = vec![
        // Depth-1 callers with varying confidence, source_file, and source_symbol.
        qualified_call_edge("z.rs::sym_a", seed, 0.95),
        qualified_call_edge("b.rs::sym_b", seed, 0.80),
        qualified_call_edge("b.rs::sym_a", seed, 0.80),
        qualified_call_edge("a.rs::sym_z", seed, 0.80),
        // Depth-2 callers with higher confidence and alphabetically earlier files
        // than the depth-1 callers — they must still come AFTER all depth-1 edges.
        qualified_call_edge("0_b.rs::d2_low", "z.rs::sym_a", 0.70),
        qualified_call_edge("0_c.rs::d2_high", "z.rs::sym_a", 1.00),
        qualified_call_edge("0_a.rs::d2_mid", "a.rs::sym_z", 0.90),
        qualified_call_edge("0_a.rs::d2_mid_2", "b.rs::sym_a", 0.90),
    ];

    let resolution = devmap_resolve::ResolutionResult {
        edges,
        receiver_types: BTreeMap::new(),
        reexport_chains: BTreeMap::new(),
        unresolved: Vec::new(),
    };
    let analysis = devmap_analyze::analyze(&[], &resolution);
    let store = Store::open_in_memory().unwrap();
    store.save_generation(&[], &resolution, &analysis).unwrap();

    let engine = StoreQueryEngine::new(&store);
    let resp = engine
        .impact(Request {
            query: seed.to_string(),
            token_budget: 4_000,
            min_confidence: 0.0,
            max_depth: 3,
        })
        .unwrap();

    let actual: Vec<(&str, &str)> = resp
        .items
        .iter()
        .map(|e| (e.source_symbol.as_str(), e.target_symbol.as_str()))
        .collect();
    assert_eq!(
        actual,
        vec![
            // Depth 1: confidence DESC, source_file ASC, target_file ASC, source_symbol ASC
            ("z.rs::sym_a", "mid/hub.rs::hub"),
            ("a.rs::sym_z", "mid/hub.rs::hub"),
            ("b.rs::sym_a", "mid/hub.rs::hub"),
            ("b.rs::sym_b", "mid/hub.rs::hub"),
            // Depth 2: confidence DESC, source_file ASC, target_file ASC, source_symbol ASC
            ("0_c.rs::d2_high", "z.rs::sym_a"),
            ("0_a.rs::d2_mid", "a.rs::sym_z"),
            ("0_a.rs::d2_mid_2", "b.rs::sym_a"),
            ("0_b.rs::d2_low", "z.rs::sym_a"),
        ]
    );
}
