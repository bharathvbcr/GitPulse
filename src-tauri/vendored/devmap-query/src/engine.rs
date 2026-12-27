use devmap_analyze::traversal::{traverse_graph_indexed, TraversalLimits, TraversalStop};
use devmap_extract::model::*;
use devmap_resolve::model::*;
use devmap_store::{GenerationEdges, Store, StoredEdge, StoredSymbol};

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use crate::cancel::Cancel;
use crate::model::*;

// The engine's helpers, by area. Each item keeps the path it had when it was
// defined in this file: public ones are re-exported below, and private ones are
// `pub(super)` there and imported here, so `engine::` names are unchanged.
mod budget;
pub mod context_pack;
mod dependencies;
mod gaps;
mod hits;
mod in_memory;
mod trace;
pub(crate) mod traversal;
mod verdict;
pub(crate) mod workspace;

use self::budget::{
    affected_test_tokens, atomic_budget_take, blast_layer_tokens, budget_page_size,
    edges_per_direction, explore_budget, explore_definition_tokens, record_test_hit,
    search_page_size, search_rank_pool_size, unavailable_response, unbuilt_response,
};
pub use self::budget::{
    budget_take, budget_take_with_total, is_test_path, BYTES_PER_TOKEN, SEARCH_PAGE_MAX,
};
pub(crate) use self::budget::{
    byte_span_to_line_range, byte_span_to_line_range_in, SEARCH_HIT_OVERHEAD_TOKENS,
};
use self::dependencies::{
    dependency_note, dependency_order, shadowed_symbol_count, DependencyFacts, InboundTarget,
};
use self::gaps::{
    analysis_coverage_gap, analysis_status_gap, analysis_status_gap_from_status,
    attribution_coverage_gap, empty_ask_gap, empty_result_gap, empty_semantic_gap,
    empty_single_term_ask_note, empty_single_term_search_note, empty_single_term_semantic_note,
    failed_parse_note, file_edge_coverage_gap, qualify_response, query_file, rank_symbol_rows,
    ranking_coverage_gap, search_coverage_gap, CallBlindStarts, RadiusSide,
    MAX_CALL_BLIND_FILES_CHECKED,
};
use self::hits::{
    cap_source_span, hit_from_stored, literal_site_tokens, resolve_skeleton_path,
    scope_report_from_narrowing, LITERAL_PAGE_CAP,
};
pub(crate) use self::hits::{
    search_hit_tokens, skeleton_symbol, skeleton_symbol_tokens, SkeletonSource,
};
pub use self::hits::{EVIDENCE_TEST_BUDGET_SHARE, EVIDENCE_TEST_DEPTH};
#[cfg(all(test, feature = "parse"))]
use self::trace::shortest_path;
pub(crate) use self::trace::PathSearch;
use self::traversal::{
    bare_callee_name, blast_radius_from_edges, blast_radius_from_edges_paginated, component_note,
    compute_node_depths, family_of_path, indexed_traversal_starts, indexed_traversal_starts_batch,
    indexed_traversed_edges, node_id_of, reached_by, refuse_ambiguous_endpoint,
    sort_traversed_edges_by_hop_depth, stratify_edges_by_depth, symbol_not_indexed_reason,
    BlastBand, BlastWalk, NamesakeRead, AFFECTED_SYMBOL_SAMPLE, DEAD_SYMBOL_TOKENS,
    EXPLORE_DEFINITION_OVERHEAD_TOKENS, MAX_NEAR_MATCH_CANDIDATES, TRAVERSAL_MAX_NODES,
};
pub use self::traversal::{traversal_starts, traversed_resolution_edges, BLAST_LAYER_NODE_SAMPLE};

fn attach_composite_caveats<T>(
    resp: &mut Response<T>,
    corpus_gap: Option<&str>,
    churn_caveat: Option<&str>,
) {
    if let Some(gap) = corpus_gap {
        resp.add_honesty_caveat(crate::honesty::HonestyCaveat::coverage_gap(
            crate::honesty::HonestyCategory::CoverageGap,
            None,
            gap,
        ));
    }
    if let Some(note) = churn_caveat {
        resp.add_honesty_caveat(crate::honesty::HonestyCaveat::coverage_gap(
            crate::honesty::HonestyCategory::CoverageGap,
            None,
            note,
        ));
    }
}

fn validate_blast_cursor_bounds(cursor: Option<&BlastBandCursor>) -> anyhow::Result<()> {
    let Some(cursor) = cursor else {
        return Ok(());
    };
    if cursor.depth == 0 {
        anyhow::bail!("blast pagination cursor depth must be at least 1");
    }
    if cursor.page_limit == Some(0) {
        anyhow::bail!("blast pagination cursor page_limit must be at least 1");
    }
    Ok(())
}

fn validate_blast_cursor_generation(
    cursor: Option<&BlastBandCursor>,
    generation: Option<u32>,
) -> anyhow::Result<()> {
    let Some(expected_gen) = cursor.and_then(|c| c.generation_id) else {
        return Ok(());
    };
    match generation {
        Some(actual) if actual == expected_gen => Ok(()),
        Some(actual) => anyhow::bail!(
            "blast pagination cursor generation mismatch: cursor expects generation {expected_gen}, store is at generation {actual}"
        ),
        None => anyhow::bail!(
            "blast pagination cursor generation mismatch: cursor expects generation {expected_gen}, store has no persisted generation"
        ),
    }
}
/// Tokens one edge costs in an answer's budget; public for callers that cut
/// an edge list to a budget themselves (`impact --no-tests`).
pub use self::traversal::{
    DepthQuotaConfig, DEFAULT_DEPTH1_QUOTA_DENOMINATOR, DEFAULT_DEPTH1_QUOTA_NUMERATOR, EDGE_TOKENS,
};

/// Add what the query said about a component to the answer's `note`, after any
/// note the walk already set.
fn attach_component_note<T>(response: &mut Response<T>, component: Option<String>) {
    let Some(component) = component else {
        return;
    };
    response.note = Some(match response.note.take() {
        Some(existing) => format!("{existing}; {component}"),
        None => component,
    });
}
use self::verdict::StoreVerdict;
pub use self::workspace::{link_candidates, workspace_search};
pub(crate) use self::workspace::{ImportProviders, Reach};
// Only the parse-gated test modules count source-span reads.
#[cfg(all(test, feature = "parse"))]
pub(crate) use self::hits::{SOURCE_SPAN_BYTES, SOURCE_SPAN_READS};

/// Most targets one composed `neighbors` request may ask about.
///
/// Sized above the five definitions the `graph_query` view measures, with room
/// for a caller that wants a few more, and far below anything that would let
/// one request monopolise the daemon: the worst case is
/// `2 * MAX_NEIGHBOR_TARGETS` sub-queries, which a client could already issue
/// as separate calls. It adds no reach the client did not have — it makes that
/// reach cost one round trip instead of thirty-two.
pub const MAX_NEIGHBOR_TARGETS: usize = 16;

/// Largest token budget any request may ask for.
///
/// A budget is how much answer the caller is willing to read, and every budget
/// buys work — rows scored, spans read, edges packed — so an unbounded one is
/// an unbounded request. 100,000 is far past what any consumer of this kernel
/// renders and small enough that one request cannot monopolise a daemon.
///
/// Owned here because the query layer is what *spends* a budget: the transport
/// validates against this and the CLI refuses past it, and separate private
/// copies of the number are separate places for one of them to drift into
/// permitting work the engine is not sized for.
pub const MAX_TOKEN_BUDGET: u32 = 100_000;

/// Deepest walk any traversal will perform, whatever `max_depth` asks for.
///
/// Depth multiplies with branching factor, so this is the difference between a
/// bounded question and one that visits the whole graph before `max_nodes`
/// stops it. Nothing in a real call graph needs 64 hops of transitive impact;
/// a walk that reaches it says so on `walk_incomplete` rather than presenting
/// a truncated radius as a complete one.
///
/// Owned here for the same reason as [`MAX_TOKEN_BUDGET`]: this is where the
/// clamp is actually applied, so this is where the number belongs.
pub const MAX_TRAVERSAL_DEPTH: usize = 64;

/// Keep `verdict` only when it describes the generation the answer was built
/// from. A verified verdict naming a different generation than `read` is
/// replaced by an explicit unverified one: the answer never claims fresh or
/// stale for a generation it did not read. Unverified verdicts pass through.
fn pin_verdict(read: Option<u32>, verdict: SourceFreshness) -> SourceFreshness {
    match (verdict.generation_id, read) {
        (Some(verdict_generation), Some(read)) if verdict_generation == read => verdict,
        (Some(verdict_generation), read) => SourceFreshness::unverified(format!(
            "the index moved from generation {} to {verdict_generation} while this answer was \
             built; run `devmap status` for a verified verdict",
            read.map_or_else(|| "none".to_string(), |g| g.to_string())
        )),
        (None, _) => verdict,
    }
}

#[cfg(test)]
mod pin_verdict_tests {
    use super::pin_verdict;
    use crate::model::SourceFreshness;

    #[test]
    fn a_matching_generation_keeps_a_verified_verdict() {
        let verdict = SourceFreshness::verified(true, 7);
        let pinned = pin_verdict(Some(7), verdict);
        assert_eq!(pinned.fresh, Some(true));
        assert_eq!(pinned.generation_id, Some(7));
        assert!(pinned.reason.is_none());
    }

    #[test]
    fn a_queue_verdict_is_not_rewritten_as_an_index_move() {
        let verdict = SourceFreshness::unverified(
            "1 changed path(s) are queued and not yet indexed; the last verified source freshness no longer describes the tree",
        );
        let pinned = pin_verdict(Some(7), verdict.clone());
        assert_eq!(pinned, verdict);
        let reason = pinned.reason.as_deref().expect("reason");
        assert!(reason.contains("queued"), "{reason}");
        assert!(!reason.contains("index moved"), "{reason}");
        let json = serde_json::to_value(&pinned).expect("json");
        let keys: Vec<_> = json.as_object().expect("object").keys().cloned().collect();
        assert_eq!(keys, ["fresh", "reason"]);
    }
}

pub struct QueryEngine<'a> {
    extractions: &'a [Extraction],
    resolution: &'a ResolutionResult,
    /// The corpus half: files extraction could not fully read.
    coverage_gap: Option<String>,
    /// The repository-wide attribution sentence. Never attached to an answer
    /// whole — its presence is what says the per-walk check has anything to
    /// look for (see `radius_attribution_gap`).
    attribution_gap: Option<String>,
}

/// Query facade over the latest durable SQLite generation. Unlike
/// `QueryEngine`, this type never extracts or resolves source files.
pub struct StoreQueryEngine<'a> {
    store: &'a Store,
    stacked: Option<&'a crate::stacked::StackedStore>,
    /// Consulted inside the long loops. Default is a flag nobody sets, so a
    /// caller that has no way to give up (the CLI) behaves exactly as before.
    cancel: Cancel,
    /// Runs inside [`Self::exit`] after the answer is built and before the
    /// verdict is read: the window a daemon commit or status refresh can land
    /// in. Tests use it to force that interleaving deterministically.
    interleave: Option<Box<dyn Fn() + Send + Sync + 'a>>,
}

/// One answer's test-entry symbols, filled on first use.
type TestSymbols = std::cell::OnceCell<std::collections::HashSet<String>>;

struct DeferredAttributionGap {
    side: RadiusSide,
    reached: BTreeSet<(String, String)>,
    trailing_caveat: Option<crate::honesty::HonestyCaveat>,
}

impl<'a> StoreQueryEngine<'a> {
    pub fn new(store: &'a Store) -> Self {
        Self {
            store,
            stacked: None,
            cancel: Cancel::new(),
            interleave: None,
        }
    }

    /// Answer over a [`crate::stacked::StackedStore`] delta overlay (`F1`, `F4`, `F10`).
    pub fn with_stacked(mut self, stacked: Option<&'a crate::stacked::StackedStore>) -> Self {
        self.stacked = stacked;
        self
    }

    /// Read the latest generation's normalized package boundaries directly from
    /// SQLite without touching the repository filesystem.
    pub fn package_manifests(&self) -> anyhow::Result<devmap_extract::PackageManifestSet> {
        Ok(self.store.latest_package_manifests()?)
    }

    /// Resolve which declared non-root package owns `file_path` directly from
    /// SQLite, returning `None` when the file sits outside any non-root
    /// manifest. Works even when `repo_root` is unavailable.
    pub fn package_for_file(
        &self,
        file_path: &str,
    ) -> anyhow::Result<Option<devmap_extract::PackageBoundary>> {
        let manifests = self.store.latest_package_manifests()?;
        Ok(manifests.owner_of(file_path).cloned())
    }

    /// Return all internal packages in the latest generation that declare a
    /// dependency on `package_id`, sorted deterministically by `package_id`.
    /// Works even when `repo_root` is unavailable.
    pub fn package_dependents(
        &self,
        package_id: &str,
    ) -> anyhow::Result<Vec<devmap_extract::PackageBoundary>> {
        let manifests = self.store.latest_package_manifests()?;
        Ok(manifests
            .dependents_of(package_id)
            .into_iter()
            .cloned()
            .collect())
    }

    pub(super) fn latest_file(
        &self,
        path: &str,
    ) -> anyhow::Result<Option<devmap_store::StoredFile>> {
        if let Some(stacked) = self.stacked {
            stacked.latest_file(path)
        } else {
            Ok(self.store.latest_file(path)?)
        }
    }

    /// Unified current-generation view over this engine's stacked overlay
    /// (when attached) or its plain base store.
    pub(crate) fn view(&self) -> &dyn crate::query_view::QueryView {
        if let Some(stacked) = self.stacked {
            stacked
        } else {
            self.store
        }
    }

    pub(super) fn latest_repo_root(&self) -> anyhow::Result<Option<String>> {
        self.view().latest_repo_root()
    }

    pub(super) fn latest_scope_inputs(
        &self,
    ) -> anyhow::Result<Option<crate::stacked::ScopeInputs>> {
        if let Some(stacked) = self.stacked.filter(|s| s.has_delta_changes()) {
            stacked.all_indexed_files()
        } else {
            let wt_root = self
                .stacked
                .map(|s| s.worktree_root().to_string_lossy().into_owned());
            Ok(self
                .store
                .latest_scope_inputs()?
                .map(|(gen, root, files)| (gen, wt_root.or(root), files)))
        }
    }

    pub fn latest_extraction_for_path(&self, path: &str) -> anyhow::Result<Option<Extraction>> {
        if let Some(stacked) = self.stacked {
            stacked.latest_extraction_for_path(path)
        } else {
            Ok(self.store.latest_extraction_for_path(path)?)
        }
    }

    /// Apply an `access_modes` filter to stored edges, reading each edge's mode
    /// from its source file's extraction. The third value discloses a spent
    /// file budget. See [`crate::access::hydrate_and_narrow`].
    fn narrow_by_access(
        &self,
        edges: Vec<ResolvedEdge>,
        access_modes: Option<&[devmap_resolve::model::AccessMode]>,
    ) -> anyhow::Result<(
        Vec<ResolvedEdge>,
        Option<crate::access::AccessAccounting>,
        Option<String>,
    )> {
        crate::access::hydrate_and_narrow(
            edges,
            access_modes,
            crate::access::DEFAULT_HYDRATION_FILE_BUDGET,
            &self.cancel,
            |path| self.latest_extraction_for_path(path),
        )
    }

    fn generation_edges_with_id(
        &self,
    ) -> anyhow::Result<Option<(u32, std::sync::Arc<GenerationEdges>)>> {
        if let Some(stacked) = self.stacked {
            stacked.generation_edges_with_id(&self.cancel)
        } else {
            Ok(self.store.generation_edges_with_id()?)
        }
    }

    /// Symbols the index records as test entry points (a `#[test]` function,
    /// a Go `TestX`, …), including ones inside non-test files such as a Rust
    /// `#[cfg(test)]` module. Public for `impact --no-tests`, which must not
    /// rely on paths alone.
    pub fn latest_test_entry_symbols(&self) -> anyhow::Result<std::collections::HashSet<String>> {
        if let Some(stacked) = self.stacked {
            stacked.latest_test_entry_symbols()
        } else {
            Ok(self.store.latest_test_entry_symbols()?)
        }
    }

    /// [`Self::latest_test_entry_symbols`], read at most once per answer: the
    /// read walks every file's payload row.
    fn test_symbols_once<'c>(
        &self,
        cell: &'c TestSymbols,
    ) -> anyhow::Result<&'c std::collections::HashSet<String>> {
        if let Some(symbols) = cell.get() {
            return Ok(symbols);
        }
        let symbols = self.latest_test_entry_symbols()?;
        Ok(cell.get_or_init(|| symbols))
    }

    /// Forward access query: inspect what symbols `target` (typically a function
    /// or method) reads and mutates by hydrating its outgoing `References` edges
    /// from the source file's `extraction_json`.
    pub fn symbol_accesses(
        &self,
        target: &str,
        options: crate::access::AccessQueryOptions,
    ) -> anyhow::Result<crate::access::AccessHydrationReport> {
        self.hydrate_accesses(target, crate::access::AccessDirection::Forward, options)
    }

    /// Reverse access query: inspect all functions/symbols that access `target`
    /// (for example a shared struct field) by hydrating incoming `References`
    /// edges from each distinct source file's `extraction_json`, up to
    /// `options.max_hydrated_files`.
    pub fn field_accessors(
        &self,
        target: &str,
        options: crate::access::AccessQueryOptions,
    ) -> anyhow::Result<crate::access::AccessHydrationReport> {
        self.hydrate_accesses(target, crate::access::AccessDirection::Reverse, options)
    }

    /// Hydrate outgoing (`Forward`) or incoming (`Reverse`) `References` edges
    /// for `target` with optional `AccessMode` semantics loaded on demand from
    /// `file_payloads.extraction_json` (clean files) or `delta_files.extraction_json`
    /// (dirty worktree files in `StackedStore`).
    pub fn hydrate_accesses(
        &self,
        target: &str,
        direction: crate::access::AccessDirection,
        options: crate::access::AccessQueryOptions,
    ) -> anyhow::Result<crate::access::AccessHydrationReport> {
        let min_confidence = devmap_store::checked_min_confidence(options.min_confidence)?;
        let reverse = direction == crate::access::AccessDirection::Reverse;
        let mut edges: Vec<StoredEdge> = Vec::new();

        if let Some((_, index)) = self.generation_edges_with_id()? {
            let exact_ids = if reverse {
                index.into_target_symbol(target)
            } else {
                index.from_source_symbol(target)
            };
            if !exact_ids.is_empty() {
                for &id in exact_ids {
                    self.cancel.check_every(edges.len())?;
                    if index.kind(id) == EdgeKind::References && index.admits(id, min_confidence) {
                        edges.push(index.stored_edge(id));
                    }
                }
            } else {
                for (sym, ids) in index.symbols(reverse) {
                    if !crate::access::symbol_matches_target(sym, target) {
                        continue;
                    }
                    for &id in ids {
                        self.cancel.check_every(edges.len())?;
                        if index.kind(id) == EdgeKind::References
                            && index.admits(id, min_confidence)
                        {
                            edges.push(index.stored_edge(id));
                        }
                    }
                }
            }
        }

        if let Some(stacked) = self.stacked {
            let min_millis = devmap_extract::model::confidence_millis(min_confidence);
            for rec in stacked.delta_reference_edges()? {
                self.cancel.check_every(edges.len())?;
                let confidence = f32::from(rec.confidence) / 100.0;
                if devmap_extract::model::confidence_millis(confidence) < min_millis {
                    continue;
                }
                let matched = if reverse {
                    crate::access::symbol_matches_target(&rec.target_symbol, target)
                } else {
                    crate::access::symbol_matches_target(&rec.source_symbol, target)
                };
                if !matched {
                    continue;
                }
                let target_file = rec
                    .target_symbol
                    .split_once("::")
                    .map(|(prefix, _)| prefix.to_string())
                    .filter(|prefix| prefix.contains('/') || prefix.contains('.'))
                    .unwrap_or_default();
                edges.push(StoredEdge {
                    source_file: rec.path,
                    target_file,
                    source_symbol: rec.source_symbol,
                    target_symbol: rec.target_symbol,
                    edge_kind: rec.edge_kind,
                    confidence,
                    resolution: None,
                });
            }
        }

        crate::access::hydrate_access_edges(target, direction, edges, &options, |path| {
            self.cancel.check()?;
            self.latest_extraction_for_path(path)
        })
    }

    /// Run `hook` between building an answer and reading its freshness verdict.
    /// Exists so a test can land a generation or refresh the verdict cache in
    /// exactly that window; production callers never set it.
    #[doc(hidden)]
    pub fn with_interleave_hook(mut self, hook: impl Fn() + Send + Sync + 'a) -> Self {
        self.interleave = Some(Box::new(hook));
        self
    }

    /// Answer under a cancellation flag the caller can trip.
    ///
    /// The IPC layer bounds a query with a timeout that frees the connection
    /// but cannot abort the blocking task behind it, so without this the
    /// abandoned traversal or corpus scan runs to completion on a pool thread
    /// with nobody left to read it. See [`crate::cancel`].
    pub fn with_cancel(mut self, cancel: Cancel) -> Self {
        self.cancel = cancel;
        self
    }

    /// The flag this engine answers under, for the query paths that live in
    /// other modules and run their own long loops.
    pub(crate) fn cancel(&self) -> &Cancel {
        &self.cancel
    }

    /// The one exit of every public method that returns a [`Response`] or a
    /// report built of them.
    ///
    /// The store's freshness verdict is read once, after the answer is built,
    /// and written onto every `Response` the answer holds — top level, nested
    /// layer, per-definition walk, refusal or success alike. Parts are built in
    /// many places (`budget_take` is shared with the in-memory engine, the
    /// blast walk builds its own layers, refusals are built with
    /// `unavailable_response`) and each of those used to need its own call, so
    /// a part built somewhere that forgot kept the placeholder "not checked"
    /// next to a real verdict. [`StoreVerdict`] has no blanket impl: a new
    /// return type does not compile through here until it says where its
    /// `Response`s are.
    /// Pre-query readiness gate: returns `Ok(Some(gen_id))` when the store has
    /// at least one persisted generation, or `Ok(None)` when it is unbuilt.
    fn require_built_generation(&self) -> anyhow::Result<Option<u32>> {
        Ok(self.store.latest_generation_id()?)
    }

    pub(crate) fn store(&self) -> &'a Store {
        self.store
    }

    /// Standard recovery action for an unbuilt or stale store backing this
    /// query engine (`devmap seed` in a linked worktree, `devmap build --manifest`
    /// otherwise).
    fn index_recovery_action(&self) -> RecoveryAction {
        if let Some(stacked) = self.stacked {
            return RecoveryAction::for_repo_root(stacked.worktree_root());
        }
        if let Ok(Some(root)) = self.store.latest_repo_root() {
            return RecoveryAction::for_repo_root(Path::new(&root));
        }
        RecoveryAction::build_index()
    }

    /// Recovery action for a query that already knows the repository or
    /// worktree root on disk.
    pub(crate) fn index_recovery_action_for(&self, repo_root: &Path) -> RecoveryAction {
        if let Some(stacked) = self.stacked {
            return RecoveryAction::for_repo_root(stacked.worktree_root());
        }
        RecoveryAction::for_repo_root(repo_root)
    }

    /// Cross-branch and multi-worktree semantic conflict query routed through
    /// [`Self::exit`] so generation pinning, source freshness, `HEAD` drift,
    /// `IndexState`, and `RecoveryAction` follow the shared [`StoreVerdict`]
    /// contract.
    pub fn semantic_conflicts(
        &self,
        repo_root: &Path,
        target_a: &str,
        target_b: &str,
        base_ref: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<crate::overlay::SemanticConflictsReport> {
        self.exit(|| {
            crate::stacked::query_semantic_conflicts_inner(
                self, repo_root, target_a, target_b, base_ref, limit,
            )
        })
    }

    /// N-by-N merge-queue planner routed through [`Self::exit`] so generation
    /// pinning, source freshness, `HEAD` drift, `IndexState`, and
    /// `RecoveryAction` follow the shared [`StoreVerdict`] contract.
    pub fn merge_queue_plan(
        &self,
        repo_root: &Path,
        targets: &[String],
        opts: &crate::merge_queue::MergeQueuePlanOptions,
    ) -> anyhow::Result<crate::merge_queue::MergeQueuePlanReport> {
        self.exit(|| crate::merge_queue::plan_merge_queue_inner(self, repo_root, targets, opts))
    }

    fn exit<R: StoreVerdict>(
        &self,
        answer: impl FnOnce() -> anyhow::Result<R>,
    ) -> anyhow::Result<R> {
        // Generation ids only grow, and every read path resolves "the latest
        // generation" when it runs. So the generation an answer read lies in
        // [before, the latest at verdict time], and the verdict -- which names
        // the latest generation at the moment it is read -- describes the answer
        // only when the two ends are the same generation.
        let before = self.store.latest_generation_id().ok().flatten();
        let mut answer = answer()?;
        if let Some(hook) = &self.interleave {
            hook();
        }
        let verdict = if let Some(stacked) = self.stacked.filter(|s| s.has_delta_changes()) {
            stacked.delta_source_freshness()
        } else {
            let v = SourceFreshness::from_store(self.store.query_source_freshness());
            pin_verdict(before, v)
        };
        answer.stamp(&verdict);
        let (state, recovery) = if before.is_none() {
            (IndexState::Unbuilt, Some(self.index_recovery_action()))
        } else {
            let is_fresh = verdict.fresh != Some(false);
            match self.store.store_health() {
                Ok(health) => {
                    let (state, default_rec) = crate::contract::status_index_health(
                        true,
                        false,
                        health.generation_id,
                        is_fresh,
                        health.search_index_damage.is_some(),
                        health.extraction_obsolete,
                        health.degraded_reason.as_deref(),
                        None,
                    );
                    let recovery = if state.is_ready() {
                        None
                    } else if default_rec.is_none()
                        || health.search_index_damage.is_some()
                        || health.extraction_obsolete
                    {
                        default_rec
                    } else {
                        Some(self.index_recovery_action())
                    };
                    (state, recovery)
                }
                Err(_) => (IndexState::Degraded, Some(self.index_recovery_action())),
            }
        };
        answer.stamp_index_health(state, recovery.as_ref());
        Ok(answer)
    }

    pub fn search(&self, req: Request<String>) -> anyhow::Result<Response<SymbolHit>> {
        self.search_filtered(req, None)
    }

    /// [`Self::search`] over the files and kinds `filter` admits.
    ///
    /// `None` is the whole repository, and that path still reads the unfiltered
    /// full-text page. A set filter is applied in SQL before the page is cut,
    /// so `total` counts only matches that pass it and `scope` echoes the
    /// filter. A prefix, language or kind that names nothing indexed is refused.
    pub fn search_filtered(
        &self,
        req: Request<String>,
        filter: Option<&crate::scope::NameQueryFilter>,
    ) -> anyhow::Result<Response<SymbolHit>> {
        self.exit(|| {
            if req.query.trim().is_empty() && filter.is_none() {
                return Ok(budget_take(Vec::new(), req.token_budget, |_| 0));
            }
            let page = search_page_size(req.token_budget);
            let pool = search_rank_pool_size(req.token_budget);
            // One snapshot. The count, the rows and the root used to be three
            // independent reads, each resolving "the latest generation" for itself,
            // so a daemon commit landing between them produced an answer stitched
            // from two generations — `shown=40 hidden=0 total=1 truncated=false`
            // was measured. `shown + hidden == total` is the contract clients
            // enforce, and it cannot be honoured by numbers describing different
            // corpora.
            //
            // `neighbors` answers the same race by *detecting* a straddle and
            // disclosing it rather than locking, on the grounds that holding the
            // store lock across a whole fan-out blocks the writer for too long.
            // That trade is about fan-outs. This is a count, one limited select and
            // one row — so the exact answer is affordable here, and an exact answer
            // beats a disclosed approximation whenever it can be had.
            let snapshot = match self.keyword_page(&req.query, pool, filter)?.into_page() {
                Ok(page) => page,
                Err(reason) => {
                    return Ok(unavailable_response(ResolutionAvailability::Unavailable {
                        reason,
                    }));
                }
            };
            let total = snapshot.total;
            let rows = snapshot.rows;
            let repo_root = snapshot.repo_root;
            // Taken off the same snapshot as the count and the rows, before either
            // is consumed, for the reason the comment above gives: a caveat
            // resolved separately could describe a different corpus from the one
            // that was searched.
            let coverage_gap = search_coverage_gap(analysis_status_gap(snapshot.analysis.as_ref()));
            let scope = snapshot.narrowing.as_ref().map(|narrowing| {
                scope_report_from_narrowing(narrowing, snapshot.analysis.as_ref())
            });
            let query = req.query.to_lowercase();
            // Rank, then truncate — R7, and the reason the pool above is wider than
            // the page below. The store cuts its page with `ORDER BY bm25(...)` and
            // this function then re-scores what survived with a different ordering
            // function, so the key that decided which rows *exist* was not the key
            // that decides which rows *rank*. A symbol named exactly `alpha` that
            // bm25 puts 150th among 200 prefix matches never entered the page, and
            // the answer led with 100 worse matches under honest counts.
            //
            // Scoring happens on the stored row, before any hit is materialised:
            // the score reads `name`/`qualified_name` and nothing else, while
            // building a hit reads the file off disk. So a ten-times wider pool
            // costs ten times the string comparisons and not one extra file read —
            // `page`, not `pool`, bounds what is materialised.
            let ranked = rank_symbol_rows(rows, &query, &self.cancel)?;
            let mut hits = Vec::with_capacity(ranked.len().min(page));
            for (score, row) in ranked.into_iter().take(page) {
                // Every iteration here opens a file. Checked per row rather than
                // per `CHECK_INTERVAL` because the unit of work is an I/O, not a
                // string comparison: a page of 200 abandoned reads is 200 reads
                // nobody is waiting for.
                self.cancel.check()?;
                hits.push(hit_from_stored(
                    row,
                    repo_root.as_deref(),
                    req.token_budget,
                    score,
                ));
            }
            let mut response = budget_take(hits, req.token_budget, search_hit_tokens);
            response.total = total;
            response.hidden = total.saturating_sub(response.shown);
            response.truncated = response.hidden > 0;
            // The pool is bounded, so on a query that matches more than it holds
            // the ranking really is over a bm25-ordered prefix. `truncated` says
            // the *list* was cut, which a caller expects; this says the *ordering*
            // was computed over a sample, which it cannot otherwise know. It is
            // `None` whenever every match was ranked, which on any ordinary query
            // is every time.
            let ranked_over_a_sample = ranking_coverage_gap(total, pool);
            // Three independent qualifications, composed rather than ranked — the
            // same shape `dependencies` and the traversals use. One is about the
            // *ordering* of what was found; one is about whether the corpus
            // searched was the whole repository; and the third is about what an
            // empty answer is entitled to mean. The second was documented here as
            // "the one that decides whether `total: 0` may be read as 'no such
            // symbol'" — but it is `None` on every healthy index, which left the
            // most confident-looking answer this API produces as the one carrying
            // the least justification. See [`empty_result_gap`].
            if let Some(reason) = ranked_over_a_sample {
                response.add_honesty_caveat(crate::honesty::HonestyCaveat::coverage_gap(
                    crate::honesty::HonestyCategory::SearchScope,
                    None,
                    reason,
                ));
            }
            if let Some(gap) = coverage_gap {
                response.add_honesty_caveat(crate::honesty::HonestyCaveat::coverage_gap(
                    crate::honesty::HonestyCategory::CoverageGap,
                    None,
                    gap,
                ));
            }
            if let Some(gap) = empty_result_gap(total, &req.query) {
                response.add_honesty_caveat(crate::honesty::HonestyCaveat::coverage_gap(
                    crate::honesty::HonestyCategory::SearchScope,
                    None,
                    gap,
                ));
            }
            if total == 0 {
                let outside = self.outside_index_reason(filter, &req.query)?;
                if let Some(note) = outside.note {
                    response.add_honesty_caveat(crate::honesty::HonestyCaveat::coverage_gap(
                        crate::honesty::HonestyCategory::SearchScope,
                        None,
                        note,
                    ));
                }
                if let Some(reason) = outside.reason {
                    response.resolution = ResolutionAvailability::Unavailable { reason };
                } else {
                    attach_component_note(
                        &mut response,
                        empty_single_term_search_note(total, &req.query),
                    );
                    if !req.query.trim().is_empty() {
                        response.recovery =
                            Some(crate::recovery::search_empty_hint(req.query.trim()));
                    }
                }
            }
            response.scope = scope;
            Ok(response)
        })
    }

    /// One keyword page, pinned to the generation the filter was checked against.
    ///
    /// A page is not the only answer: the store may hold no generation at all,
    /// or the one the filter was checked against may be pruned before the page
    /// is read. Those are different states and the caller says so.
    ///
    /// No filter calls [`Store::search_page`], whose SQL stays the unfiltered
    /// plan. A filter resolves path and language against that generation's
    /// files, then asks the store for a page whose count and rows both already
    /// satisfy it.
    fn keyword_page(
        &self,
        query: &str,
        pool: usize,
        filter: Option<&crate::scope::NameQueryFilter>,
    ) -> anyhow::Result<KeywordRead> {
        if let Some(stacked) = self.stacked.filter(|s| s.has_delta_changes()) {
            return Ok(KeywordRead::from_page(
                stacked.keyword_page(query, pool, filter)?,
            ));
        }
        let wt_root = self
            .stacked
            .map(|s| s.worktree_root().to_string_lossy().into_owned());
        let Some(filter) = filter else {
            return Ok(KeywordRead::from_page(
                self.store.search_page(query, pool)?.map(|mut page| {
                    if let Some(root) = wt_root {
                        page.repo_root = Some(root);
                    }
                    page
                }),
            ));
        };
        let Some((generation, root, files)) = self.latest_scope_inputs()? else {
            return Ok(KeywordRead::NoGeneration);
        };
        let (paths, languages) = match filter.symbol_scope()? {
            Some(scope) => {
                let resolved = scope.resolve(&files, root.as_deref())?;
                (resolved.report.paths, resolved.report.languages)
            }
            None => (Vec::new(), Vec::new()),
        };
        let narrowing = devmap_store::KeywordNarrowing {
            paths,
            languages,
            kinds: filter.kinds().to_vec(),
        };
        Ok(
            match self
                .store
                .search_page_in(generation, query, pool, Some(&narrowing))?
            {
                Some(mut page) => {
                    if let Some(root) = wt_root {
                        page.repo_root = Some(root);
                    }
                    KeywordRead::Page(Box::new(page))
                }
                // The filter was checked against `generation`, so one existed a
                // moment ago: this is a prune landing in between.
                None => KeywordRead::Pruned(generation),
            },
        )
    }

    pub fn dependencies(&self, req: Request<String>) -> anyhow::Result<Response<ResolvedEdge>> {
        self.dependencies_at_rung(req, None, None)
    }

    /// [`Self::dependencies`], narrowed to a named rung on the resolution
    /// ladder and/or symbol access modes.
    ///
    /// The floor is applied here rather than folded into `min_confidence` at
    /// the transport, because the store drops rows below its threshold before
    /// this function ever sees them — a histogram computed on what survived
    /// that could only ever report `filtered_out: 0`, which is the precise
    /// shape of "a structural absence read as an observed negative" this whole
    /// pass exists to remove. Filtering after the load and before the budget
    /// means the count is measured, and means the budget packs edges the caller
    /// actually asked for rather than spending itself on rows about to be cut.
    pub fn dependencies_at_rung(
        &self,
        req: Request<String>,
        min_rung: Option<crate::rung::Rung>,
        access_modes: Option<&[devmap_resolve::model::AccessMode]>,
    ) -> anyhow::Result<Response<ResolvedEdge>> {
        self.exit(|| {
            self.cancel.check()?;
            if self.require_built_generation()?.is_none() {
                return Ok(unbuilt_response(self.index_recovery_action()));
            }
            // An indexed file path is read first and wins a spelling collision with
            // a symbol. Anything else is a symbol query and goes through the same
            // resolution `impact` uses.
            let repo_root = self.latest_repo_root()?;
            let normalized_query =
                crate::path_norm::normalize_query_target(&req.query, repo_root.as_deref());
            let snapshot = if let Some(stacked) = self.stacked {
                stacked.file_edges(&normalized_query, req.min_confidence, &self.cancel)?
            } else {
                self.store
                    .file_edges(&normalized_query, req.min_confidence)?
            };
            let Some(snapshot) = snapshot else {
                return self.symbol_dependencies(req, &normalized_query, min_rung, access_modes);
            };
            if matches!(snapshot.file.parse_outcome, ParseOutcome::Failed { .. }) {
                return Ok(unavailable_response(ResolutionAvailability::Unavailable {
                    reason: format!("{} could not be parsed", req.query),
                }));
            }
            // The corpus half, then the sites written in this file that the
            // resolver could not bind — what this file's own list cannot show.
            let this_file =
                BTreeSet::from([(snapshot.file.path.clone(), snapshot.file.path.clone())]);
            let file_sites = self.radius_attribution_gap(
                Some(snapshot.generation),
                snapshot.analysis.as_ref(),
                &this_file,
                RadiusSide::FileCallees,
            )?;
            let corpus = self.radius_corpus_gap(
                Some(snapshot.generation),
                snapshot.analysis.as_ref(),
                &this_file,
                RadiusSide::FileCallees,
                analysis_status_gap(snapshot.analysis.as_ref()),
            )?;
            let coverage_gap = devmap_analyze::combine_reasons(
                file_edge_coverage_gap(&snapshot.file.parse_outcome),
                devmap_analyze::combine_reasons(corpus, file_sites),
            );
            self.cancel.check()?;
            let edges = snapshot
                .edges
                .into_iter()
                .map(stored_edge_to_resolved)
                .collect::<anyhow::Result<Vec<_>>>()?;
            let (edges, mut access_accounting, hydration_note) =
                self.narrow_by_access(edges, access_modes)?;
            let outbound_before_rung = edges.len();
            let (mut edges, rungs) = crate::rung::narrow(edges, min_rung);
            edges.sort_by(dependency_order);
            // Which symbols the file's spelling also names. Only a spelling with no
            // path separator can, and the index is the same one a symbol query
            // reads, so a warm daemon pays nothing for the check.
            let shadowed_symbols = if normalized_query.contains(['/', '\\']) {
                0
            } else if let Some(index) = self.generation_edges()? {
                let names: BTreeSet<&str> = index
                    .symbols(false)
                    .chain(index.symbols(true))
                    .map(|(name, _)| name)
                    .collect();
                shadowed_symbol_count(&normalized_query, names.into_iter())
            } else {
                0
            };
            let note = dependency_note(&DependencyFacts {
                query: &normalized_query,
                outbound_before_rung,
                outbound_after_rung: edges.len(),
                inbound: snapshot.inbound_edges,
                min_rung,
                shadowed_symbols,
            });
            let mut response = budget_take(edges, req.token_budget, |_| 25);
            response.rungs = Some(rungs);
            response.note = note;
            let unrecorded_note = access_accounting
                .as_ref()
                .and_then(crate::access::unrecorded_reason);
            if let Some(accounting) = access_accounting.as_mut() {
                accounting.truncated |= response.truncated || coverage_gap.is_some();
            }
            response.access_accounting = access_accounting;
            // Composed, not assigned: `budget_take` may already have set a reason
            // of its own, and a reader deciding whether to act on this list needs
            // every qualification the answer holds, not the last one written.
            response.walk_incomplete = devmap_analyze::combine_reasons(
                devmap_analyze::combine_reasons(response.walk_incomplete.take(), coverage_gap),
                devmap_analyze::combine_reasons(unrecorded_note, hydration_note),
            );
            Ok(response)
        })
    }

    /// `dependencies` for a query that is not an indexed file path: a symbol,
    /// `Type.method`, `file::symbol`, or an unindexed path.
    ///
    /// Resolved by [`indexed_traversal_starts`], the function `impact` and
    /// `trace` resolve their targets with, so the two cannot disagree about what
    /// a name means — including refusing an ambiguous bare name and listing the
    /// candidates. The answer is the resolved symbol's own outbound edges, one
    /// hop, which is what the tool is documented to return; it is not a depth-1
    /// `trace`, whose "stopped at depth 1, not the full blast radius" caveat
    /// would ride on every answer.
    ///
    /// A symbol that is indexed but calls nothing answers `Available`, empty,
    /// with its inbound edge count named. It is resolved from either side of the
    /// index for that reason: a constant is only ever a target.
    fn symbol_dependencies(
        &self,
        req: Request<String>,
        normalized_query: &str,
        min_rung: Option<crate::rung::Rung>,
        access_modes: Option<&[devmap_resolve::model::AccessMode]>,
    ) -> anyhow::Result<Response<ResolvedEdge>> {
        let min_confidence = devmap_store::checked_min_confidence(req.min_confidence)?;
        if self.require_built_generation()?.is_none() {
            return Ok(unbuilt_response(self.index_recovery_action()));
        }
        let Some(index) = self.generation_edges()? else {
            return Ok(unbuilt_response(self.index_recovery_action()));
        };
        let target = normalized_query.trim();
        let outbound_starts =
            indexed_traversal_starts(&index, target, false, min_confidence, &self.cancel)?;
        let inbound_starts =
            indexed_traversal_starts(&index, target, true, min_confidence, &self.cancel)?;
        let named: BTreeSet<(String, String)> = outbound_starts
            .iter()
            .chain(inbound_starts.iter())
            .cloned()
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
            // One side may hold a namesake the other does not: a callee-only
            // `run` and a called-only `run` are two symbols. The same rule
            // applies to a pure `Type::method` that matched no file/module.
            traversal::refuse_ambiguous(target, &named.iter().cloned().collect::<Vec<_>>())?;
        }
        if named.is_empty() {
            let label = if target.is_empty() {
                req.query.as_str()
            } else {
                target
            };
            let suggestions =
                crate::recovery::suggest_symbols_from_edges(&index, target, &self.cancel)?;
            let inline_candidates =
                &suggestions[..suggestions.len().min(MAX_NEAR_MATCH_CANDIDATES)];
            let reason = symbol_not_indexed_reason(label, inline_candidates);
            let (_, hint) = crate::recovery::symbol_miss_hint(label, suggestions, None);
            let mut response = unavailable_response(ResolutionAvailability::Unavailable { reason });
            response.recovery = Some(hint);
            return Ok(response);
        }
        self.cancel.check()?;
        let call_blind = self.call_blind_starts(named.iter().map(|(_, file)| file.as_str()))?;
        let mut ids: Vec<u32> = Vec::new();
        let sources: BTreeSet<&(String, String)> = outbound_starts.iter().collect();
        for (symbol, file) in sources {
            for id in index.from_source_symbol(symbol) {
                if index.source_file(*id) == file
                    && index.admits(*id, min_confidence)
                    && index.confidence(*id) >= min_confidence
                {
                    ids.push(*id);
                }
            }
        }
        ids.sort_unstable();
        ids.dedup();
        let mut edges = Vec::with_capacity(ids.len());
        for (checked, id) in ids.into_iter().enumerate() {
            self.cancel.check_every(checked)?;
            edges.push(stored_edge_to_resolved(index.stored_edge(id))?);
        }
        let (edges, mut access_accounting, hydration_note) =
            self.narrow_by_access(edges, access_modes)?;
        let outbound_before_rung = edges.len();
        let (mut edges, rungs) = crate::rung::narrow(edges, min_rung);
        edges.sort_by(dependency_order);
        let coverage_gap = devmap_analyze::combine_reasons(
            self.radius_corpus_gap(
                index.generation(),
                index.analysis(),
                &named,
                RadiusSide::Callees,
                analysis_status_gap(index.analysis()),
            )?,
            self.radius_attribution_gap(
                index.generation(),
                index.analysis(),
                &named,
                RadiusSide::Callees,
            )?,
        );
        // Distinct nodes, then distinct edges: a node named by several inbound
        // edges is one start, and an edge reachable from two starts is one edge.
        // Counting per `(start, edge)` made the figure quadratic in the number
        // of callers.
        let inbound_nodes: BTreeSet<(String, String)> = inbound_starts.into_iter().collect();
        let inbound_target = InboundTarget::Symbols(&inbound_nodes);
        let mut inbound_ids: BTreeSet<u32> = BTreeSet::new();
        if edges.is_empty() {
            for (symbol, _) in &inbound_nodes {
                for id in index.into_target_symbol(symbol) {
                    if index.admits(*id, min_confidence)
                        && index.confidence(*id) >= min_confidence
                        && inbound_target.admits(
                            index.source_file(*id),
                            index.source_symbol(*id),
                            index.target_file(*id),
                            index.target_symbol(*id),
                        )
                    {
                        inbound_ids.insert(*id);
                    }
                }
            }
        }
        // A target whose calls were never extracted has nothing measured:
        // refused, as `impact` refuses it, rather than answered as a leaf.
        if edges.is_empty() {
            if let Some(reason) = call_blind.refusal_when_empty(&req.query) {
                let mut response =
                    unavailable_response(ResolutionAvailability::Unavailable { reason });
                response.walk_incomplete = coverage_gap;
                return Ok(response);
            }
        }
        let note = dependency_note(&DependencyFacts {
            query: normalized_query,
            outbound_before_rung,
            outbound_after_rung: edges.len(),
            inbound: inbound_ids.len(),
            min_rung,
            shadowed_symbols: 0,
        });
        let mut response = budget_take(edges, req.token_budget, |_| EDGE_TOKENS);
        response.rungs = Some(rungs);
        response.note = note;
        let unrecorded_note = access_accounting
            .as_ref()
            .and_then(crate::access::unrecorded_reason);
        if let Some(accounting) = access_accounting.as_mut() {
            accounting.truncated |=
                response.truncated || coverage_gap.is_some() || call_blind.reason().is_some();
        }
        response.access_accounting = access_accounting;
        if let Some(gap) = coverage_gap {
            response.add_honesty_caveat(crate::honesty::HonestyCaveat::coverage_gap(
                crate::honesty::HonestyCategory::CoverageGap,
                None,
                gap,
            ));
        }
        if let Some(caveat) = call_blind.honesty_caveat() {
            response.add_honesty_caveat(caveat);
        }
        for note in unrecorded_note.into_iter().chain(hydration_note) {
            response.add_honesty_caveat(crate::honesty::HonestyCaveat::coverage_gap(
                crate::honesty::HonestyCategory::CoverageGap,
                None,
                note,
            ));
        }
        Ok(response)
    }

    pub fn impact(&self, req: Request<String>) -> anyhow::Result<Response<ResolvedEdge>> {
        self.impact_at_rung(req, None, None)
    }

    /// [`Self::impact`], narrowed to a named rung and/or symbol access modes. See
    /// [`Self::dependencies_at_rung`] for why the floor is not a confidence.
    pub fn impact_at_rung(
        &self,
        req: Request<String>,
        min_rung: Option<crate::rung::Rung>,
        access_modes: Option<&[devmap_resolve::model::AccessMode]>,
    ) -> anyhow::Result<Response<ResolvedEdge>> {
        self.exit(|| self.traverse(req, true, min_rung, access_modes))
    }

    /// [`Self::impact`], with the direct accesses its token budget hid put back.
    ///
    /// The walk `devmap access` and `devmap writers` classify is budgeted, and
    /// its budget ranks edges by confidence and path, not by what they do. A
    /// field read from enough places crowds out its one writer, and the answer
    /// to "who writes this" was then an empty list with a caveat beside it.
    ///
    /// When edges were hidden, the one-hop walk is taken again without a
    /// budget and every hidden direct edge whose access mode can be read is
    /// appended with that mode. Both walks resolve the target the same way, so
    /// a namesake `impact` keeps apart is not merged in, and each appended edge
    /// is one the first walk counted as hidden: it moves from `hidden` (and
    /// from the depth-1 omissions) to `shown`, leaving `total` as it was. An
    /// edge whose mode could not be read, because its file is past the
    /// hydration budget or does not say, stays hidden. `tokens_used` stays the
    /// budgeted walk's.
    pub fn impact_with_direct_accesses(
        &self,
        req: Request<String>,
    ) -> anyhow::Result<Response<ResolvedEdge>> {
        self.exit(|| {
            let generation = self.generation_edges_with_id()?.map(|(id, _)| id);
            let direct = Request {
                query: req.query.clone(),
                token_budget: u32::MAX,
                min_confidence: req.min_confidence,
                max_depth: req.max_depth.min(1),
            };
            let mut response = self.traverse(req, true, None, None)?;
            if response.hidden == 0 {
                return Ok(response);
            }
            let key = |edge: &ResolvedEdge| {
                (
                    edge.source_file.clone(),
                    edge.target_file.clone(),
                    edge.source_symbol.clone(),
                    edge.target_symbol.clone(),
                    edge.edge_kind,
                )
            };
            let mut seen: HashSet<_> = response.items.iter().map(key).collect();
            let (references, mut found): (Vec<_>, Vec<_>) = self
                .traverse(direct, true, None, None)?
                .items
                .into_iter()
                .filter(|edge| {
                    matches!(edge.edge_kind, EdgeKind::References | EdgeKind::TaintFlow)
                        && seen.insert(key(edge))
                })
                .partition(|edge| edge.edge_kind == EdgeKind::References);
            let (references, _, _) = self.narrow_by_access(
                references,
                Some(&[
                    devmap_resolve::model::AccessMode::Read,
                    devmap_resolve::model::AccessMode::Write,
                    devmap_resolve::model::AccessMode::ReadWrite,
                ]),
            )?;
            found.extend(references);
            // Two walks over two generations do not describe one set of edges,
            // so nothing can be moved between their counts.
            if self.generation_edges_with_id()?.map(|(id, _)| id) != generation {
                return Ok(response);
            }
            let moved = u32::try_from(found.len())
                .unwrap_or(u32::MAX)
                .min(response.hidden);
            found.truncate(moved as usize);
            response.items.extend(found);
            response.shown += moved;
            response.hidden -= moved;
            response.truncated = response.hidden > 0;
            if let Some(omitted) = response.honesty.omitted_by_depth.get_mut(&1) {
                *omitted = omitted.saturating_sub(moved as usize);
                if *omitted == 0 {
                    response.honesty.omitted_by_depth.remove(&1);
                }
            }
            Ok(response)
        })
    }

    /// [`Self::impact`], with the reached symbols banded by distance.
    ///
    /// The flat edge list answers *what*; the bands answer *how far*, and until
    /// this existed every consumer that needed the second derived it from the
    /// first. Deriving it is not possible — an edge list does not carry the hop
    /// at which the walk reached each endpoint — so the derivation was a guess,
    /// and the guess in this repository asserted `depth: 1` and
    /// `confidence: extracted` for every symbol a depth-3 walk returned.
    ///
    /// One generation, one index, two readings of it. Both halves come from the
    /// same [`GenerationEdges`] snapshot, so the edge list and the bands cannot
    /// describe different states of the repository the way a client issuing two
    /// calls could — the straddle [`Self::neighbors_at_rung`] has to detect and
    /// retry is not expressible here.
    ///
    /// **No rung floor.** [`Self::blast_walk`] filters on `min_confidence` and
    /// has no rung, so accepting one would narrow the edges and leave the bands
    /// wide — a composed answer whose two halves disagree about what the caller
    /// asked for, which is the defect `neighbors_at_rung` documents. A caller
    /// that wants a floor asks [`Self::impact_at_rung`] and gets an answer whose
    /// filter is uniform.
    ///
    /// The budget is split, not doubled: `token_budget / 2` to the bands and the
    /// remainder to the edges, as [`Self::affected_tests`] splits its own. A
    /// caller asking for 2,000 tokens is answered in 2,000.
    pub fn impact_layered(&self, req: Request<String>) -> anyhow::Result<LayeredImpact> {
        self.impact_layered_with_cursor(req, None)
    }

    /// Paginated single-target inbound layered impact.
    ///
    /// When `cursor` is `Some`, resumes deterministically after
    /// `(cursor.depth, cursor.after_symbol)` with up to `cursor.page_limit`
    /// symbols per band (defaulting to `BLAST_LAYER_NODE_SAMPLE = 50`).
    /// Fails closed if `cursor.depth == 0`, `cursor.page_limit == Some(0)`, or
    /// `cursor.generation_id` does not match the store's current generation.
    pub fn impact_layered_with_cursor(
        &self,
        req: Request<String>,
        cursor: Option<&BlastBandCursor>,
    ) -> anyhow::Result<LayeredImpact> {
        self.exit(|| {
            devmap_store::checked_min_confidence(req.min_confidence)?;
            validate_blast_cursor_bounds(cursor)?;
            let layer_budget = req.token_budget / 2;
            let edge_budget = req.token_budget.saturating_sub(layer_budget);
            let Some((generation, index)) = self.generation_edges_with_id()? else {
                validate_blast_cursor_generation(cursor, None)?;
                let reason = "no persisted generation is available".to_string();
                return Ok(LayeredImpact {
                    edges: unavailable_response(ResolutionAvailability::Unavailable {
                        reason: reason.clone(),
                    }),
                    blast_radius: BlastRadius {
                        seeds: Vec::new(),
                        unmatched_targets: vec![req.query],
                        layers: unavailable_response(ResolutionAvailability::Unavailable {
                            reason,
                        }),
                        seeds_total: 0,
                        seeds_omitted: 0,
                        total_impacted: 0,
                        nodes_omitted: 0,
                        next_cursor: None,
                    },
                });
            };
            validate_blast_cursor_generation(cursor, Some(generation))?;
            let direction = index.directed(true, req.min_confidence);
            let repo_root = self.latest_repo_root()?;
            let target = crate::path_norm::normalize_query_target(&req.query, repo_root.as_deref());
            let min_confidence = req.min_confidence;
            let (mut edges, bands) = self.traverse_walked(
                &index,
                &direction,
                Request {
                    query: target.clone(),
                    token_budget: edge_budget,
                    ..req
                },
                None,
                None,
                Some(layer_budget),
                cursor,
            )?;
            let added = self.attach_unresolved_namesakes(
                generation,
                &index,
                &target,
                min_confidence,
                edge_budget,
                &mut edges,
            )?;
            // `Some` by construction: `band_budget` was `Some` on the call above,
            // and every return path of `traverse_walked` maps it.
            let mut blast_radius = bands.ok_or_else(|| {
                anyhow::anyhow!("a banded traversal returned no bands; this is a bug in the kernel")
            })?;
            // One answer, two halves: the bands are as incomplete as the edges.
            if let Some(note) = added {
                blast_radius.layers.add_honesty_caveat(
                    crate::honesty::HonestyCaveat::coverage_gap(
                        crate::honesty::HonestyCategory::UnresolvedAttribution,
                        None,
                        note,
                    ),
                );
            }
            if let Some(note) = self.note_failed_parses(&mut edges)? {
                blast_radius.layers.add_honesty_caveat(
                    crate::honesty::HonestyCaveat::coverage_gap(
                        crate::honesty::HonestyCategory::ParseFailure,
                        None,
                        note,
                    ),
                );
            }
            Ok(LayeredImpact {
                edges,
                blast_radius,
            })
        })
    }

    /// Multi-seed inbound layered impact in a single `blast_walk`.
    ///
    /// Runs one `blast_walk` over all `targets`, then executes
    /// `attach_unresolved_namesakes` and `note_failed_parses` once rather than
    /// once per seed.
    ///
    /// Backward-compatible single-page entry point: returns the first page of
    /// blast bands and populates `blast_radius.next_cursor` when additional
    /// symbols remain. Call [`Self::impact_layered_many_with_cursor`] to step
    /// through subsequent pages.
    pub fn impact_layered_many(
        &self,
        targets: &[String],
        token_budget: u32,
        min_confidence: f32,
        max_depth: usize,
    ) -> anyhow::Result<LayeredImpact> {
        self.impact_layered_many_with_cursor(targets, token_budget, min_confidence, max_depth, None)
    }

    /// Paginated multi-seed inbound layered impact in a single `blast_walk`.
    ///
    /// When `cursor` is `Some`, resumes deterministically after
    /// `(cursor.depth, cursor.after_symbol)` with up to `cursor.page_limit`
    /// symbols per band (defaulting to `BLAST_LAYER_NODE_SAMPLE = 50`).
    /// Fails closed if `cursor.page_limit == Some(0)` or if
    /// `cursor.generation_id` does not match the store's current generation.
    pub fn impact_layered_many_with_cursor(
        &self,
        targets: &[String],
        token_budget: u32,
        min_confidence: f32,
        max_depth: usize,
        cursor: Option<&BlastBandCursor>,
    ) -> anyhow::Result<LayeredImpact> {
        self.exit(|| {
            devmap_store::checked_min_confidence(min_confidence)?;
            validate_blast_cursor_bounds(cursor)?;
            let layer_budget = token_budget / 2;
            let edge_budget = token_budget.saturating_sub(layer_budget);
            let empty_layered = |reason: String| LayeredImpact {
                edges: unavailable_response(ResolutionAvailability::Unavailable {
                    reason: reason.clone(),
                }),
                blast_radius: BlastRadius {
                    seeds: Vec::new(),
                    unmatched_targets: targets.to_vec(),
                    layers: unavailable_response(ResolutionAvailability::Unavailable { reason }),
                    seeds_total: 0,
                    seeds_omitted: 0,
                    total_impacted: 0,
                    nodes_omitted: 0,
                    next_cursor: None,
                },
            };
            if targets.is_empty() {
                return Ok(empty_layered(
                    "impact_layered_many requires at least one target".to_string(),
                ));
            }
            let Some((generation, index)) = self.generation_edges_with_id()? else {
                validate_blast_cursor_generation(cursor, None)?;
                return Ok(empty_layered(
                    "no persisted generation is available".to_string(),
                ));
            };
            validate_blast_cursor_generation(cursor, Some(generation))?;
            let walk = self.blast_walk(&index, targets, max_depth, min_confidence)?;
            let seeds = walk.seeds.clone();
            let mut blast_radius =
                walk.into_radius_paginated(layer_budget, cursor, Some(generation));
            let mut edges = budget_take(Vec::<ResolvedEdge>::new(), edge_budget, |_| EDGE_TOKENS);
            edges.merge_honesty(blast_radius.layers.honesty.clone());
            let added = self.attach_unresolved_namesakes_for_starts(
                generation,
                targets,
                &seeds,
                edge_budget,
                &mut edges,
            )?;
            if let Some(note) = added {
                let (category, count) = match edges.unresolved_namesakes.as_ref() {
                    Some(n) => (
                        crate::honesty::HonestyCategory::UnresolvedAttribution,
                        Some(n.sites.len().saturating_add(n.sites_omitted)),
                    ),
                    None => (crate::honesty::HonestyCategory::CoverageGap, None),
                };
                blast_radius.layers.add_honesty_caveat(
                    crate::honesty::HonestyCaveat::coverage_gap(category, count, note),
                );
            }
            if let Some(note) = self.note_failed_parses(&mut edges)? {
                blast_radius.layers.add_honesty_caveat(
                    crate::honesty::HonestyCaveat::coverage_gap(
                        crate::honesty::HonestyCategory::ParseFailure,
                        None,
                        note,
                    ),
                );
            }
            Ok(LayeredImpact {
                edges,
                blast_radius,
            })
        })
    }

    /// Multi-seed inbound blast walk returning every reached band without
    /// `BLAST_LAYER_NODE_SAMPLE` slicing or token-budget trimming.
    ///
    /// Mirrors `affected_tests_inner`'s direct consumption of `walk.bands` so
    /// programmatic consumers such as regression analysis do not lose callers
    /// past the 50-symbol presentation sample, while preserving the
    /// unresolved-namesake and failed-parse disclosures from
    /// [`Self::impact_layered_many`].
    pub fn blast_walk_unsampled_many(
        &self,
        targets: &[String],
        min_confidence: f32,
        max_depth: usize,
    ) -> anyhow::Result<UnsampledBlastWalk> {
        devmap_store::checked_min_confidence(min_confidence)?;
        let empty_walk = |reason: String| UnsampledBlastWalk {
            seeds: Vec::new(),
            unmatched_targets: targets.to_vec(),
            bands: Vec::new(),
            total_impacted: 0,
            resolution: ResolutionAvailability::Unavailable { reason },
            walk_incomplete: None,
            honesty: crate::honesty::HonestySummary::default(),
        };
        if targets.is_empty() {
            return Ok(empty_walk(
                "blast_walk_unsampled_many requires at least one target".to_string(),
            ));
        }
        let Some((generation, index)) = self.generation_edges_with_id()? else {
            return Ok(empty_walk(
                "no persisted generation is available".to_string(),
            ));
        };
        let walk = self.blast_walk(&index, targets, max_depth, min_confidence)?;
        let resolution = match walk.unavailable_reason() {
            Some(reason) => ResolutionAvailability::Unavailable { reason },
            None => ResolutionAvailability::Available,
        };
        let mut honesty = walk.honesty_summary();
        let mut notes_sink = budget_take(Vec::<ResolvedEdge>::new(), 0, |_| EDGE_TOKENS);
        if let Some(note) = self.attach_unresolved_namesakes_for_starts(
            generation,
            targets,
            &walk.seeds,
            0,
            &mut notes_sink,
        )? {
            let (category, count) = match notes_sink.unresolved_namesakes.as_ref() {
                Some(n) => (
                    crate::honesty::HonestyCategory::UnresolvedAttribution,
                    Some(n.sites.len().saturating_add(n.sites_omitted)),
                ),
                None => (crate::honesty::HonestyCategory::CoverageGap, None),
            };
            honesty.push(crate::honesty::HonestyCaveat::coverage_gap(
                category, count, note,
            ));
        }
        if let Some(note) = self.note_failed_parses(&mut notes_sink)? {
            honesty.push(crate::honesty::HonestyCaveat::coverage_gap(
                crate::honesty::HonestyCategory::ParseFailure,
                None,
                note,
            ));
        }
        let walk_incomplete = honesty.legacy_walk_incomplete();
        let bands = walk
            .bands
            .into_iter()
            .map(|band| UnsampledBlastBand {
                depth: band.depth,
                members: band.members,
                node_confidences: band.node_confidences,
                lowest_confidence: band.lowest_confidence,
                node_count: band.node_count,
            })
            .collect();
        Ok(UnsampledBlastWalk {
            seeds: walk.seeds,
            unmatched_targets: walk.unmatched,
            bands,
            total_impacted: walk.total_impacted,
            resolution,
            walk_incomplete,
            honesty,
        })
    }

    /// Answer both call-graph directions for several targets in one pass.
    ///
    /// This is a composition, not new analysis: each target still gets exactly
    /// the [`Self::impact`] and [`Self::trace`] it would have got on its own,
    /// under the same budget and the same `min_confidence` — both directions,
    /// so the two halves of one answer cannot disagree about what the filter
    /// meant, nor about which file the target names. What it removes is the
    /// per-direction round trip — the caller pays one, not `2 * targets.len()`.
    ///
    /// The fan-out is bounded and the bound is *refused*, never silently
    /// applied: more than [`MAX_NEIGHBOR_TARGETS`] targets is an error, so
    /// nobody can read a truncated answer as a complete one. A caller that
    /// needs more must ask again, and know that it did.
    ///
    /// Cancellation is checked between targets, so a composed request cannot
    /// outlive its client by the whole fan-out.
    pub fn neighbors(
        &self,
        targets: &[String],
        token_budget: u32,
        min_confidence: f32,
        max_depth: usize,
    ) -> anyhow::Result<Vec<Neighbors>> {
        self.neighbors_at_rung(targets, token_budget, min_confidence, max_depth, None, None)
    }

    /// [`Self::neighbors`], narrowed to a named rung and/or symbol access modes.
    ///
    /// A composition must accept every filter its parts accept. `min_rung` was
    /// pinned to `None` inside this fan-out while `impact` and `deps` — the two
    /// queries it *is* — each took a floor, so a caller could ask either half
    /// for deterministic-only edges and could not ask for both at once.
    ///
    /// That is the third parameter to be pinned here and the third to be a
    /// defect: `min_confidence` was hardcoded 0.0 on the inbound side, so one
    /// answer's two halves disagreed about the caller's filter; `max_depth` was
    /// pinned to 1, invisible to a composition test that compared at depth 1.
    /// Both notes are still in the body below, a few lines from where this
    /// argument now travels, because the pattern is the point: a fan-out that
    /// drops a filter answers the *broader* question, plausibly, and nothing in
    /// the response says so — the caller reads a wide list as the narrow one
    /// they asked for, which is the direction no reader guards against.
    pub fn neighbors_at_rung(
        &self,
        targets: &[String],
        token_budget: u32,
        min_confidence: f32,
        max_depth: usize,
        min_rung: Option<crate::rung::Rung>,
        access_modes: Option<&[devmap_resolve::model::AccessMode]>,
    ) -> anyhow::Result<Vec<Neighbors>> {
        self.exit(|| {
            if targets.len() > MAX_NEIGHBOR_TARGETS {
                anyhow::bail!(
                    "neighbors accepts at most {} targets, got {}",
                    MAX_NEIGHBOR_TARGETS,
                    targets.len()
                );
            }
            // A composed answer must come from one generation.
            //
            // The fan-out used to be `2 * targets.len()` sub-queries, each taking
            // and releasing the store lock on its own. A build committing
            // mid-fan-out left one answer describing two different snapshots of the
            // repository — measured at 25 of 62 composed answers under contention —
            // and nothing in the response disclosed it. That is not a regression
            // against the separate `impact`/`deps` calls this replaced, which
            // straddled the same way; but those were visibly separate exchanges and
            // this is sold as one.
            //
            // `neighbors_once` now reads the edge table once for the whole
            // fan-out, so the parts of one answer can no longer disagree with each
            // other about the graph. The check below stays because that read is
            // still not atomic with the two generation probes around it: a commit
            // landing between the first probe and the read produces an answer from
            // a generation the caller was not told about. One read narrows the
            // window; it does not close it, and an undisclosed straddle is the
            // defect either way.
            //
            // Detected rather than locked out: holding the store lock across the
            // whole fan-out would block the writer for the duration of a composed
            // query, which is a worse trade. Commits are rare, so one retry
            // resolves nearly all of them; a second straddle is reported on every
            // direction instead of being smoothed over, because a caller that
            // cannot tell is the actual defect.
            self.read_composed(
                || {
                    self.neighbors_once(
                        targets,
                        token_budget,
                        min_confidence,
                        max_depth,
                        min_rung,
                        access_modes,
                    )
                },
                |answers, note| {
                    for entry in answers {
                        qualify_response(&mut entry.callers, note);
                        qualify_response(&mut entry.callees, note);
                    }
                },
            )
        })
    }

    /// Bound retry work without holding the writer's lock across a fan-out.
    /// A second straddle qualifies every independently consumable response.
    fn read_composed<T>(
        &self,
        mut read: impl FnMut() -> anyhow::Result<T>,
        qualify: impl Fn(&mut T, &str),
    ) -> anyhow::Result<T> {
        for attempt in 0..2 {
            self.cancel.check()?;
            let before = self.store.latest_generation_id()?;
            let mut answer = read()?;
            let after = self.store.latest_generation_id()?;
            if before == after {
                return Ok(answer);
            }
            if attempt == 1 {
                qualify(
                    &mut answer,
                    &format!(
                        "the index moved from generation {before:?} to {after:?} while this \
                     composed answer was being assembled, twice in a row; its parts may \
                     describe different snapshots"
                    ),
                );
                return Ok(answer);
            }
        }
        unreachable!("the loop returns on both attempts")
    }

    /// One pass of the composition. See [`Self::neighbors`] for the retry that
    /// keeps a composed answer inside a single generation.
    fn neighbors_once(
        &self,
        targets: &[String],
        token_budget: u32,
        min_confidence: f32,
        max_depth: usize,
        min_rung: Option<crate::rung::Rung>,
        access_modes: Option<&[devmap_resolve::model::AccessMode]>,
    ) -> anyhow::Result<Vec<Neighbors>> {
        // Nothing asked, nothing read. Without this the hoisted load below
        // would pull the whole edge table to answer a request with no targets.
        if targets.is_empty() {
            return Ok(Vec::new());
        }
        // One edge load for the whole fan-out.
        //
        // `impact` and `trace` each begin by reading and converting every edge
        // in the generation, so a composed answer over N targets paid for that
        // 2N times — 16 full reads for the eight-target fan-out the daemon
        // sends, of a table that does not change between them. On a
        // 660,000-edge store the read is 38 ms and the conversion 33 ms, so
        // fifteen of those sixteen reads were 1.07 s of a 2.56 s answer.
        //
        // This is the same hoist `explore` already performs, for the same
        // reason and through the same seam: `traverse_over` *is* the body of
        // `impact`/`trace` once the edges are in hand, so every direction below
        // gets exactly the traversal, budget and `walk_incomplete` reason it
        // got before — the ownership of the load moved, nothing else. The
        // filter is `min_confidence`, which is one value for the whole request,
        // so a single load can serve every target and both directions.
        //
        // It also makes the composition *more* coherent than it was: the parts
        // of one answer now share one edge snapshot instead of racing each
        // other. The generation straddle check in [`Self::neighbors`] still
        // wraps this, because the load is not the only store read here.
        //
        // What is hoisted is the *index*, and it is not built here at all: the
        // store keeps one per generation, so the fan-out pays a hash lookup per
        // target rather than a whole-generation scan — and so does a single
        // `impact`, which is the half a per-request index cannot reach. One
        // directed view per direction, three words each over the shared index,
        // because a walk must not be given a direction that disagrees with the
        // adjacency it reads.
        devmap_store::checked_min_confidence(min_confidence)?;
        let Some(index) = self.generation_edges()? else {
            return Ok(targets
                .iter()
                .map(|target| {
                    let unavailable = || {
                        unavailable_response(ResolutionAvailability::Unavailable {
                            reason: "no persisted generation is available".to_string(),
                        })
                    };
                    Neighbors {
                        target: target.clone(),
                        callers: unavailable(),
                        callees: unavailable(),
                    }
                })
                .collect());
        };
        let inbound = index.directed(true, min_confidence);
        let outbound = index.directed(false, min_confidence);
        let repo_root = self.latest_repo_root()?;
        let mut answers = Vec::with_capacity(targets.len());
        for target in targets {
            // Plain `check`, not `check_every`: the latter consults the flag
            // once per CHECK_INTERVAL (512) iterations, and this loop runs at
            // most MAX_NEIGHBOR_TARGETS (16) times, so it would fire on target
            // 0 and never again.
            //
            // In practice cancellation already lands inside `traverse_over`,
            // which checks the flag on either side of the walk, so this is not
            // what rescues a cancelled request — measurement confirms a
            // composition stops partway through either way. It closes the gap
            // *between* sub-queries, and costs one relaxed load per target.
            self.cancel.check()?;
            let normalized_target =
                crate::path_norm::normalize_query_target(target, repo_root.as_deref());
            // `min_confidence` applies to *both* directions. It was hardcoded to
            // 0.0 here, which silently discarded the caller's filter on the
            // inbound side: one composed answer would report every caller while
            // reporting only the callees that cleared the threshold, so its two
            // halves disagreed about what the filter meant. It is now applied
            // once, in the shared `resolved_edges(min_confidence)` above, and
            // again inside `traverse_over` — so the two halves cannot diverge
            // by construction rather than by both remembering to pass it.
            let mut callers = self.traverse_over(
                &index,
                &inbound,
                Request {
                    query: normalized_target.clone(),
                    token_budget,
                    min_confidence,
                    max_depth,
                },
                min_rung,
                access_modes,
            )?;
            if access_modes.is_some() {
                self.note_failed_parses(&mut callers)?;
            }
            // Outbound edges come from whichever query can actually answer
            // for this target's shape.
            //
            // `dependencies` resolves a *file* path, so for a symbol id it
            // returned `Unavailable: … is not indexed` — every time. The
            // composed `query` view therefore reported its callees as unknown
            // for every symbol-shaped query, which is honest but useless, and
            // the earlier attempt to fix it by asking about the containing file
            // was worse: a function's "callees" became the whole file's
            // outbound edges, so symbols appeared to call themselves.
            //
            // The forward traversal is symbol-scoped and answers exactly the
            // question. `latest_file` — the store's own notion of what is a
            // file — picks between them, rather than sniffing for `::`.
            // Outbound edges come from the forward traversal, for every target
            // shape — not from `dependencies`.
            //
            // `dependencies` resolves a *file* path, so for a symbol id it
            // always answered `Unavailable: … is not indexed` and `callees`
            // never carried anything for a symbol query. For a file it answered,
            // but wrongly for this field: its SQL matches
            // `sp.path = ?2 OR tp.path = ?2`, so "outbound edges" included
            // edges pointing *into* the file, and a file appeared in its own
            // callee list — the same "symbols appeared to call themselves"
            // shape, surviving on the file path.
            //
            // Worse, mixing the two resolvers made one answer incoherent:
            // `impact` matches by suffix (`path_matches`: `ends_with("/{query}")`)
            // while `dependencies` matches exactly, so with both `core.py` and
            // `pkg/core.py` indexed, the callers described one file and the
            // callees another. One resolver for both directions removes that by
            // construction.
            //
            // `deps` the command is unchanged; only this composition's `callees`
            // tightened to what the field has always claimed to be.
            //
            // `max_depth` is the caller's, on this side too. It was pinned at
            // 1 here — a leftover from when this field was answered by
            // `dependencies`, which is a one-hop query by construction — while
            // the inbound half above walked the depth the caller asked for. A
            // composed answer at depth 3 therefore reported a three-level
            // caller tree beside a single hop of callees, with nothing in it
            // saying which half had been cut short: exactly the defect the
            // `min_confidence` note above describes and closes, surviving in
            // the parameter beside it. `neighbors_composition.rs` compares
            // every field of both halves against the calls they replace and
            // could not see it, because it makes every comparison at depth 1 —
            // the one depth where the pinned value and the requested one agree.
            let shared_suggestions = if matches!(
                callers.resolution,
                ResolutionAvailability::Unavailable { .. }
            ) {
                callers
                    .recovery
                    .as_ref()
                    .filter(|hint| hint.kind == crate::model::RecoveryKind::SymbolNotFound)
                    .map(|hint| hint.suggestions.as_slice())
            } else {
                None
            };
            let callees = self.traverse_over_with_suggestions(
                &index,
                &outbound,
                Request {
                    query: normalized_target,
                    token_budget,
                    min_confidence,
                    max_depth,
                },
                min_rung,
                access_modes,
                shared_suggestions,
            )?;
            answers.push(Neighbors {
                target: target.clone(),
                callers,
                callees,
            });
        }
        Ok(answers)
    }

    pub fn trace(&self, req: Request<String>) -> anyhow::Result<Response<ResolvedEdge>> {
        self.trace_at_rung(req, None)
    }

    /// [`Self::trace`], narrowed to a named rung. See
    /// [`Self::dependencies_at_rung`] for why the floor is not a confidence.
    pub fn trace_at_rung(
        &self,
        req: Request<String>,
        min_rung: Option<crate::rung::Rung>,
    ) -> anyhow::Result<Response<ResolvedEdge>> {
        self.exit(|| self.traverse(req, false, min_rung, None))
    }

    /// Return one deterministic shortest path from `from` to `to`.
    ///
    /// A scoped trace is atomic under token budgeting: a prefix that does not
    /// reach the requested destination is not a valid answer, so an
    /// insufficient budget returns zero items with `truncated = true`.
    pub fn trace_between(
        &self,
        req: Request<(String, String)>,
    ) -> anyhow::Result<Response<ResolvedEdge>> {
        self.exit(|| {
            self.cancel.check()?;
            devmap_store::checked_min_confidence(req.min_confidence)?;
            let Some(index) = self.generation_edges()? else {
                return Ok(unavailable_response(ResolutionAvailability::Unavailable {
                    reason: "no persisted generation is available".to_string(),
                }));
            };
            let (from, to) = req.query;
            let repo_root = self.latest_repo_root()?;
            let from_norm =
                crate::path_norm::normalize_query_target(from.trim(), repo_root.as_deref());
            let to_norm = crate::path_norm::normalize_query_target(to.trim(), repo_root.as_deref());
            let from = from_norm.trim();
            let to = to_norm.trim();
            if from.is_empty() || to.is_empty() {
                return Ok(unavailable_response(ResolutionAvailability::Unavailable {
                    reason: "scoped trace endpoints must not be empty; pass a symbol name, file \
path, or `file::symbol` for both `from` and `to`"
                        .to_string(),
                }));
            }
            // `trace X X` walked the graph from `X` looking for `X`, never counted
            // the start as reached, and reported the walk's budget — "stopped at
            // depth 3 after visiting 44 nodes; whether a path exists is unknown" —
            // for a question the walk cannot answer. Whether a cycle passes through
            // a symbol is `impact`'s question; a scoped trace needs two endpoints.
            if from == to {
                return Ok(unavailable_response(ResolutionAvailability::Unavailable {
                    reason: format!(
                        "{from:?} and {to:?} are the same symbol; a scoped trace needs two \
                     different endpoints (whether a cycle passes through it is an \
                     `impact` question)"
                    ),
                }));
            }
            // Enforce bare-name disambiguation on both endpoints before
            // walking the graph, aligned with `impact`, single-target `trace`,
            // `neighbors`, and `affected_tests`.
            refuse_ambiguous_endpoint(&index, from, req.min_confidence, &self.cancel)?;
            refuse_ambiguous_endpoint(&index, to, req.min_confidence, &self.cancel)?;
            let from_indexed = !indexed_traversal_starts(&index, from, false, 0.0, &self.cancel)?
                .is_empty()
                || !indexed_traversal_starts(&index, from, true, 0.0, &self.cancel)?.is_empty();
            let to_indexed = !indexed_traversal_starts(&index, to, false, 0.0, &self.cancel)?
                .is_empty()
                || !indexed_traversal_starts(&index, to, true, 0.0, &self.cancel)?.is_empty();
            let (search, mut walked) = if !from_indexed || !to_indexed {
                (PathSearch::NoPath, BTreeSet::new())
            } else {
                let edges = self.resolved_edges(&index, req.min_confidence)?;
                trace::shortest_path_walked(
                    &edges,
                    from,
                    to,
                    req.max_depth.min(MAX_TRAVERSAL_DEPTH),
                    5_000,
                    &self.cancel,
                )?
            };
            // If `from` had no resolved outbound edges, still check unbound calls
            // inside `from` itself so a leaf whose only calls went unbound says so.
            let mut radius_side = RadiusSide::Callees;
            if walked.is_empty() {
                let inbound = indexed_traversal_starts(&index, from, true, 0.0, &self.cancel)?;
                walked.extend(inbound);
                if walked.is_empty() {
                    match crate::query_match::classify(from) {
                        crate::query_match::StartQuery::Qualified { file, .. } => {
                            walked.insert((from.to_string(), file.to_string()));
                        }
                        crate::query_match::StartQuery::Path(path) => {
                            radius_side = RadiusSide::FileCallees;
                            walked.insert((path.to_string(), path.to_string()));
                        }
                        crate::query_match::StartQuery::Symbol(_)
                        | crate::query_match::StartQuery::Nothing => {}
                    }
                }
            }
            // Corpus parse-coverage half + per-walk attribution gap (only unbound
            // calls inside nodes this trace actually walked, matching `impact`,
            // `trace`, `affected`, and `neighbors`) + call-blind endpoint check.
            let attribution = self.radius_attribution_gap(
                index.generation(),
                index.analysis(),
                &walked,
                radius_side,
            )?;
            let call_blind = self.call_blind_starts(
                query_file(from)
                    .into_iter()
                    .chain(query_file(to))
                    .chain(walked.iter().map(|(_, file)| file.as_str())),
            )?;
            let corpus = self.radius_corpus_gap(
                index.generation(),
                index.analysis(),
                &walked,
                radius_side,
                analysis_status_gap(index.analysis()),
            )?;
            let mut envelope = crate::honesty::HonestyEnvelope::with_freshness(
                crate::model::SourceFreshness::default(),
            );
            if let Some(gap) = corpus {
                envelope.push_coverage_gap(crate::honesty::HonestyCategory::CoverageGap, None, gap);
            }
            if let Some(gap) = attribution {
                envelope.push_coverage_gap(
                    crate::honesty::HonestyCategory::UnresolvedAttribution,
                    None,
                    gap,
                );
            }
            if let Some(caveat) = call_blind.honesty_caveat() {
                envelope.push_caveat(caveat);
            }
            let unavailable_with_recovery =
                |reason: String,
                 recovery: Option<crate::model::RecoveryHint>,
                 extra: Option<crate::honesty::HonestySummary>| {
                    let mut response =
                        unavailable_response(ResolutionAvailability::Unavailable { reason });
                    let mut env = envelope.clone();
                    if let Some(extra) = extra {
                        env.extend_summary(extra);
                    }
                    env.apply_honesty_to_response(&mut response);
                    response.recovery = recovery;
                    response
                };
            let path = match search {
                PathSearch::Found(path) => path,
                // The only outcome that is a claim about the graph — unless one
                // or both endpoints are not in the index at all, in which case
                // the absent endpoint is named with near-match candidates.
                PathSearch::NoPath => {
                    if from_indexed && to_indexed {
                        let reason = format!("no indexed path from {from:?} to {to:?}");
                        return Ok(unavailable_with_recovery(reason, None, None));
                    }
                    let from_candidates = if from_indexed {
                        Vec::new()
                    } else {
                        crate::recovery::suggest_symbols_from_edges(&index, from, &self.cancel)?
                    };
                    let to_candidates = if to_indexed {
                        Vec::new()
                    } else {
                        crate::recovery::suggest_symbols_from_edges(&index, to, &self.cancel)?
                    };
                    let from_inline =
                        &from_candidates[..from_candidates.len().min(MAX_NEAR_MATCH_CANDIDATES)];
                    let to_inline =
                        &to_candidates[..to_candidates.len().min(MAX_NEAR_MATCH_CANDIDATES)];
                    let reason = match (from_indexed, to_indexed) {
                        (false, true) => format!(
                            "source endpoint {}",
                            symbol_not_indexed_reason(from, from_inline)
                        ),
                        (true, false) => format!(
                            "target endpoint {}",
                            symbol_not_indexed_reason(to, to_inline)
                        ),
                        (false, false) => {
                            let mut parts = Vec::new();
                            if !from_inline.is_empty() {
                                parts.push(format!(
                                    "Close matches for {from:?}: {}.",
                                    from_inline.join(", ")
                                ));
                            }
                            if !to_inline.is_empty() {
                                parts.push(format!(
                                    "Close matches for {to:?}: {}.",
                                    to_inline.join(", ")
                                ));
                            }
                            if parts.is_empty() {
                                format!(
                                    "neither {from:?} nor {to:?} is indexed. Try devmap_search to find matching symbols."
                                )
                            } else {
                                format!(
                                    "neither {from:?} nor {to:?} is indexed. {} Try devmap_search to find matching symbols.",
                                    parts.join(" ")
                                )
                            }
                        }
                        (true, true) => unreachable!("handled above"),
                    };
                    // Interleave candidates when both endpoints are missing so
                    // neither endpoint's suggestions are starved by the 5-item cap.
                    let mut suggestions = Vec::new();
                    let max_len = from_candidates.len().max(to_candidates.len());
                    for i in 0..max_len {
                        for candidate in [from_candidates.get(i), to_candidates.get(i)]
                            .into_iter()
                            .flatten()
                        {
                            if suggestions.len() < crate::recovery::MAX_RECOVERY_SUGGESTIONS
                                && !suggestions.contains(candidate)
                            {
                                suggestions.push(candidate.clone());
                            }
                        }
                    }
                    let (_, hint) = crate::recovery::endpoint_miss_hint(
                        (!from_indexed).then_some(from),
                        (!to_indexed).then_some(to),
                        suggestions,
                    );
                    return Ok(unavailable_with_recovery(reason, Some(hint), None));
                }
                // A limit stopped the walk, so the graph was never asked. Saying
                // "no path" here is how an agent concludes two symbols are
                // unrelated when the path is merely longer than `max_depth`.
                PathSearch::Exhausted {
                    depth_capped,
                    node_capped,
                    visited,
                    max_depth,
                    max_nodes,
                } => {
                    let mut limits = Vec::new();
                    if depth_capped {
                        limits.push(format!("depth {max_depth}"));
                    }
                    if node_capped {
                        limits.push(format!("{max_nodes} nodes"));
                    }
                    let limits = if limits.is_empty() {
                        "its budget".to_string()
                    } else {
                        limits.join(" and ")
                    };
                    let (reason, hint) =
                        crate::recovery::path_exhausted_hint(from, to, &limits, visited);
                    let stop = TraversalStop {
                        depth_capped,
                        node_capped,
                        ..TraversalStop::default()
                    };
                    let mut stop_summary = crate::honesty::HonestySummary::from_traversal_stop(
                        &stop, max_depth, max_nodes,
                    );
                    if stop_summary.is_empty() {
                        stop_summary.push(crate::honesty::HonestyCaveat::WalkCap {
                            category: crate::honesty::HonestyCategory::NodeLimit,
                            count: Some(visited),
                            message: format!(
                                "path search exhausted {limits} after visiting {visited} node(s)"
                            ),
                        });
                    }
                    return Ok(unavailable_with_recovery(
                        reason,
                        Some(hint),
                        Some(stop_summary),
                    ));
                }
            };
            let mut response = atomic_budget_take(path, req.token_budget, |_| 25);
            envelope.apply_honesty_to_response(&mut response);
            Ok(response)
        })
    }

    /// Every edge in the latest generation at or above `min_confidence`, in
    /// engine form.
    ///
    /// One owner for the conversion, and the one place the whole edge set is
    /// walked before any traversal starts — so it is where an abandoned
    /// request stops earliest. It reads the store's shared per-generation rows
    /// rather than a private copy of them, so the whole-set materialisation is
    /// one allocation of `ResolvedEdge`s and not a `StoredEdge` clone before
    /// it. Only `trace_between` still needs the whole set; everything else
    /// asks [`Self::generation_edges`] for the adjacency and pays for the
    /// edges it reaches.
    fn resolved_edges(
        &self,
        index: &GenerationEdges,
        min_confidence: f32,
    ) -> anyhow::Result<Vec<ResolvedEdge>> {
        let min_confidence = devmap_store::checked_min_confidence(min_confidence)?;
        let mut edges = Vec::new();
        for id in 0..index.len() as u32 {
            self.cancel.check_every(id as usize)?;
            if !index.admits(id, min_confidence) {
                continue;
            }
            // The one whole-generation materialisation left, and the row is
            // built here rather than held for the life of the index: only
            // `trace_between` needs every edge as a `ResolvedEdge`, and it is
            // about to own all of them anyway.
            edges.push(stored_edge_to_resolved(index.stored_edge(id))?);
        }
        Ok(edges)
    }

    /// The latest generation's adjacency, or `None` when nothing is persisted.
    ///
    /// Built once per generation and memoised in the store, so a long-lived
    /// `devmap mcp` pays for it on the first graph question after a build and
    /// not on every question. The index is a snapshot of one generation: a
    /// build that lands mid-walk cannot mix two generations into one answer,
    /// and the next call after it gets the new one.
    fn generation_edges(&self) -> anyhow::Result<Option<std::sync::Arc<GenerationEdges>>> {
        Ok(self.generation_edges_with_id()?.map(|(_, index)| index))
    }

    fn traverse(
        &self,
        req: Request<String>,
        reverse: bool,
        min_rung: Option<crate::rung::Rung>,
        access_modes: Option<&[devmap_resolve::model::AccessMode]>,
    ) -> anyhow::Result<Response<ResolvedEdge>> {
        // Before the generation lookup, not after: an unevaluable threshold is
        // a refusal whatever the store holds, and answering "no persisted
        // generation is available" to a caller who asked an unanswerable
        // question tells them about the store when the fault is in the request.
        devmap_store::checked_min_confidence(req.min_confidence)?;
        // The store lock is released before the index is returned — the store
        // locks, reads and drops — so nothing below this line holds it. An
        // abandoned traversal therefore cannot block the drain loop's writes
        // while it unwinds.
        let Some((generation, index)) = self.generation_edges_with_id()? else {
            return Ok(unavailable_response(ResolutionAvailability::Unavailable {
                reason: "no persisted generation is available".to_string(),
            }));
        };
        let direction = index.directed(reverse, req.min_confidence);
        let repo_root = self.latest_repo_root()?;
        let normalized_query =
            crate::path_norm::normalize_query_target(&req.query, repo_root.as_deref());
        let component = component_note(&index, &normalized_query, reverse, &self.cancel)?;
        let normalized_req = Request {
            query: normalized_query.clone(),
            ..req
        };
        if !reverse {
            let mut response =
                self.traverse_over(&index, &direction, normalized_req, min_rung, access_modes)?;
            attach_component_note(&mut response, component);
            return Ok(response);
        }
        let target = normalized_query;
        let min_confidence = normalized_req.min_confidence;
        let token_budget = normalized_req.token_budget;
        let mut response =
            self.traverse_over(&index, &direction, normalized_req, min_rung, access_modes)?;
        attach_component_note(&mut response, component);
        self.attach_unresolved_namesakes(
            generation,
            &index,
            &target,
            min_confidence,
            token_budget,
            &mut response,
        )?;
        if let (Some(accounting), Some(namesakes)) = (
            response.access_accounting.as_mut(),
            response.unresolved_namesakes.as_ref(),
        ) {
            if namesakes.truncated || namesakes.names_not_checked > 0 {
                accounting.truncated = true;
            }
        }
        // A failed caller file publishes no call, so the walk above cannot
        // name it. The note is the lower bound. Forward `dependencies` does
        // not attach it: a parse failure is not an outbound edge.
        self.note_failed_parses(&mut response)?;
        Ok(response)
    }

    /// Say which files failed to parse, on an answer whose caller set is
    /// otherwise a lower bound. The store lock is not held by the caller.
    /// A failed read stays an error: an empty note would read as a clean walk.
    fn note_failed_parses<T>(&self, response: &mut Response<T>) -> anyhow::Result<Option<String>> {
        let (total, paths) = if let Some(stacked) = self.stacked {
            stacked.latest_parse_failures()?
        } else {
            self.store.latest_parse_failures()?
        };
        let note = failed_parse_note(total, &paths);
        if let Some(reason) = &note {
            response.add_honesty_caveat(crate::honesty::HonestyCaveat::coverage_gap(
                crate::honesty::HonestyCategory::ParseFailure,
                Some(total),
                reason.clone(),
            ));
        }
        Ok(note)
    }

    /// Attach the ledger's unresolved sites that name `target` to an `impact`
    /// answer, and say so in `walk_incomplete` when there are any.
    ///
    /// The names come from the walk's own starts when it has them, and from the
    /// query text when it has none — the second is not a corner case. A method
    /// whose every caller went unresolved has no inbound edge, so it is no
    /// traversal start, and that is precisely the method whose callers are all
    /// in the ledger.
    ///
    /// `generation` is the one `index` was built from. The ledger is read at
    /// that generation, so the edges and the candidates describe one state of
    /// the repository even when a daemon commits between the two reads.
    ///
    /// Returns the qualification it added, so a caller holding a second half
    /// of the same answer (`impact_layered`'s bands) can carry it too.
    fn attach_unresolved_namesakes<T>(
        &self,
        generation: u32,
        index: &GenerationEdges,
        target: &str,
        min_confidence: f32,
        token_budget: u32,
        response: &mut Response<T>,
    ) -> anyhow::Result<Option<String>> {
        // A refused start query (an ambiguous bare name) has already been
        // reported by the walk; the names below then come from the query text.
        let starts = indexed_traversal_starts(index, target, true, min_confidence, &self.cancel)
            .unwrap_or_default();
        self.attach_unresolved_namesakes_for_starts(
            generation,
            &[target.to_string()],
            &starts,
            token_budget,
            response,
        )
    }

    fn attach_unresolved_namesakes_for_starts<T>(
        &self,
        generation: u32,
        targets: &[String],
        starts: &[(String, String)],
        token_budget: u32,
        response: &mut Response<T>,
    ) -> anyhow::Result<Option<String>> {
        let mut namesakes = match self.unresolved_namesakes_many(generation, targets, starts)? {
            NamesakeRead::NotApplicable => return Ok(None),
            NamesakeRead::GenerationGone => {
                // Checked, and could not be answered consistently: saying
                // nothing here would read as "the ledger holds no candidates".
                let note = format!(
                    "the unresolved ledger could not be read at generation {generation}, the one \
                     these edges came from (it was pruned mid-query); callers the resolver could \
                     not bind are not listed — ask again"
                );
                response.add_honesty_caveat(crate::honesty::HonestyCaveat::coverage_gap(
                    crate::honesty::HonestyCategory::CoverageGap,
                    None,
                    note.clone(),
                ));
                return Ok(Some(note));
            }
            NamesakeRead::Read(namesakes) => namesakes,
        };
        let mut added = None;
        if !namesakes.sites.is_empty() || namesakes.truncated {
            added = devmap_analyze::combine_reasons(
                added,
                Some(format!(
                    "{}{} unresolved call site(s) name {} and are not edges — an untyped \
                     receiver, a module loaded by path; they are listed in \
                     `unresolved_namesakes` as candidates to verify, not as callers",
                    if namesakes.truncated { "at least " } else { "" },
                    namesakes.sites.len(),
                    namesakes.names.join(", "),
                )),
            );
        }
        // A capped check must not read as a clean one: an empty `sites` with
        // names left unchecked is "not looked", not "none there".
        if namesakes.names_not_checked > 0 {
            added = devmap_analyze::combine_reasons(
                added,
                Some(format!(
                    "the unresolved ledger was checked for {} name(s) only; {} more were not \
                     looked up (`unresolved_namesakes.names_not_checked`)",
                    namesakes.names.len(),
                    namesakes.names_not_checked,
                )),
            );
        }
        let site_budget = token_budget / 4;
        let full_len = namesakes.sites.len();
        let mut used = 0u32;
        let mut keep = 0usize;
        for site in &namesakes.sites {
            let bytes = site.source_file.len()
                + site.source_symbol.len()
                + site.callee_name.len()
                + site.receiver.as_deref().map_or(0, str::len)
                + site.classification.len();
            let cost = u32::try_from(bytes / BYTES_PER_TOKEN as usize)
                .unwrap_or(u32::MAX)
                .saturating_add(24);
            if used.saturating_add(cost) > site_budget {
                break;
            }
            used = used.saturating_add(cost);
            keep += 1;
        }
        namesakes.sites.truncate(keep);
        namesakes.sites_omitted = full_len.saturating_sub(keep);
        if let Some(reason) = &added {
            response.add_honesty_caveat(crate::honesty::HonestyCaveat::coverage_gap(
                crate::honesty::HonestyCategory::UnresolvedAttribution,
                Some(full_len),
                reason.clone(),
            ));
        }
        response.unresolved_namesakes = Some(namesakes);
        Ok(added)
    }

    /// The unresolved call sites at `generation` whose callee is the bare name
    /// of a target — one ledger read for every name.
    ///
    /// `starts` are `(qualified symbol, file)`. With none, the name is read off
    /// the query itself; a path query names no callee. Sites in another
    /// language family than the start that named them are counted and dropped.
    /// With no start there is no family to compare, and every site is kept.
    /// Only the `parse`-gated `pruned_generation_namesake` tests call it.
    #[cfg(all(test, feature = "parse"))]
    fn unresolved_namesakes(
        &self,
        generation: u32,
        target: &str,
        starts: &[(String, String)],
    ) -> anyhow::Result<NamesakeRead> {
        self.unresolved_namesakes_many(generation, &[target.to_string()], starts)
    }

    fn unresolved_namesakes_many(
        &self,
        generation: u32,
        targets: &[String],
        starts: &[(String, String)],
    ) -> anyhow::Result<NamesakeRead> {
        // name → (families of the starts that carry it, concrete (symbol, file) pairs).
        type NamesakeStartInfo = (BTreeSet<LangFamily>, Vec<(String, String)>);
        type WantedNamesake = (String, BTreeSet<LangFamily>, Vec<(String, String)>);
        let mut wanted: BTreeMap<String, NamesakeStartInfo> = BTreeMap::new();
        for (symbol, file) in starts {
            if !symbol.contains("::") {
                continue; // a file node: it is not called by name
            }
            if let Some(name) = bare_callee_name(symbol) {
                let entry = wanted.entry(name.to_string()).or_default();
                entry.0.insert(family_of_path(file));
                entry.1.push((symbol.clone(), file.clone()));
            }
        }
        if wanted.is_empty() {
            for target in targets {
                let (name, families) = match crate::query_match::classify(target.trim()) {
                    crate::query_match::StartQuery::Qualified { file, symbol } => (
                        bare_callee_name(symbol),
                        if crate::query_match::looks_like_path(file) {
                            BTreeSet::from([family_of_path(file)])
                        } else {
                            BTreeSet::new()
                        },
                    ),
                    crate::query_match::StartQuery::Symbol(name) => {
                        (bare_callee_name(name), BTreeSet::new())
                    }
                    crate::query_match::StartQuery::Path(_)
                    | crate::query_match::StartQuery::Nothing => (None, BTreeSet::new()),
                };
                if let Some(name) = name {
                    wanted
                        .entry(name.to_string())
                        .or_default()
                        .0
                        .extend(families);
                }
            }
            if wanted.is_empty() {
                return Ok(NamesakeRead::NotApplicable);
            }
        }
        let names_not_checked = wanted.len().saturating_sub(MAX_NAMESAKE_NAMES);
        let wanted: Vec<WantedNamesake> = wanted
            .into_iter()
            .take(MAX_NAMESAKE_NAMES)
            .map(|(name, (families, sym_files))| (name, families, sym_files))
            .collect();
        let names: Vec<String> = wanted.iter().map(|(name, _, _)| name.clone()).collect();
        self.cancel.check()?;

        let has_concrete_starts = wanted.iter().any(|(_, _, sf)| !sf.is_empty());
        if has_concrete_starts {
            let mut symbols: Vec<(String, String)> = Vec::new();
            let mut target_files = Vec::new();
            for (_, _, sym_files) in &wanted {
                for (sym, file) in sym_files {
                    symbols.push((sym.clone(), file.clone()));
                    target_files.push(file.clone());
                }
            }
            let manifests = self.store.package_manifests_for_generation(generation)?;
            let Some(export_map) = self
                .store
                .symbol_export_status_at_generation(generation, &symbols)?
            else {
                return Ok(NamesakeRead::GenerationGone);
            };
            let Some(importers) = self
                .store
                .importing_files_for_targets(generation, &target_files)?
            else {
                return Ok(NamesakeRead::GenerationGone);
            };

            let mut scopes_by_name: BTreeMap<
                String,
                BTreeSet<(devmap_store::AttributionScopeKind, String)>,
            > = BTreeMap::new();
            let mut probe_key_set: BTreeSet<devmap_store::ScopedBucketKey> = BTreeSet::new();
            let mut outer_keys_by_name: BTreeMap<String, Vec<devmap_store::ScopedBucketKey>> =
                BTreeMap::new();

            for (name, families, sym_files) in &wanted {
                let mut allowed = BTreeSet::new();
                for (sym, file) in sym_files {
                    let is_exported = export_map.get(sym.as_str()).copied().unwrap_or(true);
                    allowed.extend(gaps::allowed_scopes_for_symbol(
                        file,
                        is_exported,
                        &manifests,
                        &importers,
                    ));
                }
                for (scope_kind, scope_id) in &allowed {
                    probe_key_set.insert(devmap_store::ScopedBucketKey::new(
                        *scope_kind,
                        scope_id.as_str(),
                        name.as_str(),
                    ));
                }
                if !families.is_empty() {
                    let mut outer_keys = Vec::new();
                    for pkg in &manifests.packages {
                        if allowed.contains(&(
                            devmap_store::AttributionScopeKind::Package,
                            pkg.package_id.clone(),
                        )) {
                            continue;
                        }
                        let key = devmap_store::ScopedBucketKey::new(
                            devmap_store::AttributionScopeKind::Package,
                            pkg.package_id.as_str(),
                            name.as_str(),
                        );
                        probe_key_set.insert(key.clone());
                        outer_keys.push(key);
                    }
                    for &family in LangFamily::ALL {
                        if families.iter().any(|target| family.admits(*target)) {
                            continue;
                        }
                        let lang_id = family.scope_id();
                        if allowed.contains(&(
                            devmap_store::AttributionScopeKind::Lang,
                            lang_id.to_string(),
                        )) {
                            continue;
                        }
                        let key = devmap_store::ScopedBucketKey::new(
                            devmap_store::AttributionScopeKind::Lang,
                            lang_id,
                            name.as_str(),
                        );
                        probe_key_set.insert(key.clone());
                        outer_keys.push(key);
                    }
                    outer_keys_by_name.insert(name.clone(), outer_keys);
                }
                scopes_by_name.insert(name.clone(), allowed);
            }

            let probe_keys: Vec<devmap_store::ScopedBucketKey> =
                probe_key_set.into_iter().collect();
            if let Some(buckets) = self
                .store
                .scoped_attribution_buckets(generation, &probe_keys)?
            {
                let mut overflow_names: Vec<String> = Vec::new();
                let mut bucket_sites_by_name: BTreeMap<
                    String,
                    Vec<devmap_store::ScopedAttributionSite>,
                > = BTreeMap::new();

                for (name, _, _) in &wanted {
                    let Some(allowed) = scopes_by_name.get(name) else {
                        continue;
                    };
                    let mut seen = BTreeSet::new();
                    let mut sites = Vec::new();
                    let mut has_overflow = false;
                    for (scope_kind, scope_id) in allowed {
                        let key = devmap_store::ScopedBucketKey::new(
                            *scope_kind,
                            scope_id.as_str(),
                            name.as_str(),
                        );
                        let Some(bucket) = buckets.get(&key) else {
                            continue;
                        };
                        if bucket.is_truncated() {
                            has_overflow = true;
                        }
                        for site in &bucket.sites {
                            if seen.insert((
                                site.source_file.clone(),
                                site.source_symbol.clone(),
                                site.receiver.clone(),
                                site.classification.clone(),
                            )) {
                                sites.push(site.clone());
                            }
                        }
                    }
                    if has_overflow {
                        overflow_names.push(name.clone());
                    } else {
                        bucket_sites_by_name.insert(name.clone(), sites);
                    }
                }

                let mut overflow_found = if overflow_names.is_empty() {
                    BTreeMap::new()
                } else {
                    let Some(found) = self.store.unattributed_sites_naming(
                        generation,
                        &overflow_names,
                        MAX_NAMESAKE_SITES_PER_NAME,
                    )?
                    else {
                        return Ok(NamesakeRead::GenerationGone);
                    };
                    found
                };

                let mut namesakes = UnresolvedNamesakes {
                    generation_id: generation,
                    names_not_checked,
                    ..UnresolvedNamesakes::default()
                };
                for (name, families, _) in wanted {
                    let allowed = scopes_by_name.get(&name);
                    if let Some((rows, truncated)) = overflow_found.remove(&name) {
                        namesakes.truncated |= truncated;
                        for row in rows {
                            if let Some(stacked) = self.stacked {
                                let src = Path::new(&row.source_file);
                                if stacked.overlay().is_file_tombstoned(src)
                                    || stacked.overlay().modified_files.contains_key(src)
                                {
                                    continue;
                                }
                            }
                            if let Some(allowed) = allowed {
                                if !gaps::site_in_allowed_scopes(
                                    &row.source_file,
                                    &manifests,
                                    allowed,
                                ) {
                                    if !families.is_empty() {
                                        let site_family = family_of_path(&row.source_file);
                                        if !families
                                            .iter()
                                            .any(|target| site_family.admits(*target))
                                        {
                                            namesakes.other_language_sites += 1;
                                        }
                                    }
                                    continue;
                                }
                            }
                            let withheld = devmap_extract::secret::is_secret_path(&row.source_file)
                                .then(|| devmap_extract::secret::WITHHELD_SECRET_PATH.to_string());
                            let receiver = match (&withheld, row.receiver) {
                                (Some(_), Some(_)) => Some(String::new()),
                                (_, receiver) => receiver,
                            };
                            namesakes.sites.push(UnresolvedSite {
                                source_file: row.source_file,
                                source_symbol: row.source_symbol,
                                callee_name: name.clone(),
                                receiver,
                                classification: row.classification,
                                withheld,
                            });
                        }
                    } else if let Some(sites) = bucket_sites_by_name.remove(&name) {
                        for site in sites {
                            if let Some(stacked) = self.stacked {
                                let src = Path::new(&site.source_file);
                                if stacked.overlay().is_file_tombstoned(src)
                                    || stacked.overlay().modified_files.contains_key(src)
                                {
                                    continue;
                                }
                            }
                            let withheld = devmap_extract::secret::is_secret_path(
                                &site.source_file,
                            )
                            .then(|| devmap_extract::secret::WITHHELD_SECRET_PATH.to_string());
                            let receiver = match (&withheld, site.receiver) {
                                (Some(_), Some(_)) => Some(String::new()),
                                (_, receiver) => receiver,
                            };
                            namesakes.sites.push(UnresolvedSite {
                                source_file: site.source_file,
                                source_symbol: site.source_symbol,
                                callee_name: name.clone(),
                                receiver,
                                classification: site.classification,
                                withheld,
                            });
                        }
                        if !families.is_empty() {
                            if let Some(outer_keys) = outer_keys_by_name.get(&name) {
                                for key in outer_keys {
                                    let Some(bucket) = buckets.get(key) else {
                                        continue;
                                    };
                                    let mut non_admitted = 0usize;
                                    for site in &bucket.sites {
                                        if let Some(stacked) = self.stacked {
                                            let src = Path::new(&site.source_file);
                                            if stacked.overlay().is_file_tombstoned(src)
                                                || stacked
                                                    .overlay()
                                                    .modified_files
                                                    .contains_key(src)
                                            {
                                                continue;
                                            }
                                        }
                                        let site_family = family_of_path(&site.source_file);
                                        if !families
                                            .iter()
                                            .any(|target| site_family.admits(*target))
                                        {
                                            non_admitted += 1;
                                        }
                                    }
                                    if non_admitted > 0 {
                                        namesakes.other_language_sites += non_admitted;
                                        if key.scope_kind
                                            == devmap_store::AttributionScopeKind::Lang
                                        {
                                            namesakes.other_language_sites +=
                                                bucket.overflow_count as usize;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    namesakes.names.push(name);
                }
                return Ok(NamesakeRead::Read(namesakes));
            }
        }

        // Deterministic fallback for pre-v43 generations, generations without
        // v43 bucket rows, or start-less queries: read only unattributed sites
        // (never explained classes) with fail-closed LangFamily scoping.
        let Some(mut found) = self.store.unattributed_sites_naming(
            generation,
            &names,
            MAX_NAMESAKE_SITES_PER_NAME,
        )?
        else {
            return Ok(NamesakeRead::GenerationGone);
        };
        let mut namesakes = UnresolvedNamesakes {
            generation_id: generation,
            names_not_checked,
            ..UnresolvedNamesakes::default()
        };
        for (name, families, _) in wanted {
            let (rows, truncated) = found.remove(&name).unwrap_or_default();
            namesakes.truncated |= truncated;
            for row in rows {
                if let Some(stacked) = self.stacked {
                    let src = Path::new(&row.source_file);
                    if stacked.overlay().is_file_tombstoned(src)
                        || stacked.overlay().modified_files.contains_key(src)
                    {
                        continue;
                    }
                }
                if !families.is_empty() {
                    let site_family = family_of_path(&row.source_file);
                    if !families.iter().any(|target| site_family.admits(*target)) {
                        namesakes.other_language_sites += 1;
                        continue;
                    }
                }
                let withheld = devmap_extract::secret::is_secret_path(&row.source_file)
                    .then(|| devmap_extract::secret::WITHHELD_SECRET_PATH.to_string());
                // Same rule as the hit builders: the key stays, the text goes.
                let receiver = match (&withheld, row.receiver) {
                    (Some(_), Some(_)) => Some(String::new()),
                    (_, receiver) => receiver,
                };
                namesakes.sites.push(UnresolvedSite {
                    source_file: row.source_file,
                    source_symbol: row.source_symbol,
                    callee_name: name.clone(),
                    receiver,
                    classification: row.classification,
                    withheld,
                });
            }
            namesakes.names.push(name);
        }
        Ok(NamesakeRead::Read(namesakes))
    }

    /// The traversal itself, over an index the caller already holds.
    ///
    /// Split out of [`Self::traverse`] because `explore` needs `2 * n + 1`
    /// walks for one answer and every one of them used to re-read and
    /// re-convert the whole generation's edge table — 271,543 rows on the
    /// ScholarLM corpus. The walk is unchanged; what moved is where the
    /// adjacency comes from. Every caller still gets exactly the traversal
    /// `impact`/`trace` performs, including the `walk_incomplete` reason,
    /// because there is only one implementation of it.
    fn traverse_over(
        &self,
        index: &GenerationEdges,
        direction: &devmap_store::DirectedEdges<'_>,
        req: Request<String>,
        min_rung: Option<crate::rung::Rung>,
        access_modes: Option<&[devmap_resolve::model::AccessMode]>,
    ) -> anyhow::Result<Response<ResolvedEdge>> {
        self.traverse_over_with_suggestions(index, direction, req, min_rung, access_modes, None)
    }

    fn traverse_over_with_suggestions(
        &self,
        index: &GenerationEdges,
        direction: &devmap_store::DirectedEdges<'_>,
        req: Request<String>,
        min_rung: Option<crate::rung::Rung>,
        access_modes: Option<&[devmap_resolve::model::AccessMode]>,
        cached_suggestions: Option<&[String]>,
    ) -> anyhow::Result<Response<ResolvedEdge>> {
        let summary = self.generation_summary(index.generation())?;
        Ok(self
            .traverse_walked_inner(
                index,
                direction,
                req,
                min_rung,
                access_modes,
                None,
                None,
                false,
                summary.as_deref(),
                None,
                None,
                cached_suggestions,
            )?
            .0)
    }

    pub(super) fn generation_summary(
        &self,
        generation: Option<u32>,
    ) -> anyhow::Result<Option<std::sync::Arc<devmap_store::GenerationSummarySnapshot>>> {
        let Some(gen_id) = generation else {
            return Ok(None);
        };
        Ok(self.store.generation_summary_snapshot(gen_id)?)
    }

    fn definition_language_with_summary(
        &self,
        path: &str,
        summary: Option<&devmap_store::GenerationSummarySnapshot>,
    ) -> anyhow::Result<Option<String>> {
        if let Some(summary) = summary {
            if let Some(stacked) = self.stacked {
                return match stacked.overlay_file_override(path) {
                    crate::stacked::OverlayFileOverride::Tombstoned
                    | crate::stacked::OverlayFileOverride::InvalidPath => Ok(None),
                    crate::stacked::OverlayFileOverride::Added(ext) => {
                        Ok(Some(if ext.language == "c" {
                            devmap_extract::model::code_language_of(&ext.language, &ext.engine)
                                .to_string()
                        } else {
                            ext.language.clone()
                        }))
                    }
                    crate::stacked::OverlayFileOverride::FallbackBase(normalized) => Ok(summary
                        .file_meta(&normalized)
                        .map(|m| m.display_language.to_string())),
                };
            }
            return Ok(summary
                .file_meta(path)
                .map(|m| m.display_language.to_string()));
        }
        Ok(self.latest_file(path)?.map(|file| {
            if file.language == "c" {
                devmap_extract::model::code_language_of(&file.language, &file.engine).to_string()
            } else {
                file.language
            }
        }))
    }

    #[allow(clippy::too_many_arguments)]
    fn traverse_over_deferred(
        &self,
        index: &GenerationEdges,
        direction: &devmap_store::DirectedEdges<'_>,
        req: Request<String>,
        min_rung: Option<crate::rung::Rung>,
        access_modes: Option<&[devmap_resolve::model::AccessMode]>,
        summary: Option<&devmap_store::GenerationSummarySnapshot>,
        precomputed_starts: Option<Vec<(String, String)>>,
        precomputed_opposite_starts: Option<&[(String, String)]>,
    ) -> anyhow::Result<(Response<ResolvedEdge>, Option<DeferredAttributionGap>)> {
        let (response, _, deferred) = self.traverse_walked_inner(
            index,
            direction,
            req,
            min_rung,
            access_modes,
            None,
            None,
            true,
            summary,
            precomputed_starts,
            precomputed_opposite_starts,
            None,
        )?;
        Ok((response, deferred))
    }

    /// [`Self::traverse_over`], optionally banding the same walk by distance.
    ///
    /// One body, so `impact` and `impact --layers` cannot answer from two
    /// different walks. `band_budget` is `None` for every caller that wants only
    /// the edge list — which is the walk unchanged, byte for byte — and `Some`
    /// for [`Self::impact_layered`], which needs the *same* edges partitioned by
    /// the hop the walk reached them at.
    ///
    /// The bands are computed here rather than by a second walk over the store
    /// for one reason: they must describe *this* answer. [`Self::blast_walk`]
    /// walks the generation index directly and does not apply the reverse-
    /// direction exclusions the traversal applies — no upward containment, no
    /// file-level imports out of a symbol node — so a radius from there names
    /// nodes this answer's edge list does not contain. That is the right shape
    /// for `explore` and `affected`, which ask a wider question; it is the wrong
    /// shape for an answer whose other half is the edge list itself.
    #[allow(clippy::too_many_arguments)]
    fn traverse_walked(
        &self,
        index: &GenerationEdges,
        direction: &devmap_store::DirectedEdges<'_>,
        req: Request<String>,
        min_rung: Option<crate::rung::Rung>,
        access_modes: Option<&[devmap_resolve::model::AccessMode]>,
        band_budget: Option<u32>,
        band_cursor: Option<&BlastBandCursor>,
    ) -> anyhow::Result<(Response<ResolvedEdge>, Option<BlastRadius>)> {
        let summary = self.generation_summary(index.generation())?;
        let (response, bands, _) = self.traverse_walked_inner(
            index,
            direction,
            req,
            min_rung,
            access_modes,
            band_budget,
            band_cursor,
            false,
            summary.as_deref(),
            None,
            None,
            None,
        )?;
        Ok((response, bands))
    }

    #[allow(clippy::too_many_arguments)]
    fn traverse_walked_inner(
        &self,
        index: &GenerationEdges,
        direction: &devmap_store::DirectedEdges<'_>,
        req: Request<String>,
        min_rung: Option<crate::rung::Rung>,
        access_modes: Option<&[devmap_resolve::model::AccessMode]>,
        band_budget: Option<u32>,
        band_cursor: Option<&BlastBandCursor>,
        defer_attribution: bool,
        summary: Option<&devmap_store::GenerationSummarySnapshot>,
        precomputed_starts: Option<Vec<(String, String)>>,
        precomputed_opposite_starts: Option<&[(String, String)]>,
        cached_suggestions: Option<&[String]>,
    ) -> anyhow::Result<(
        Response<ResolvedEdge>,
        Option<BlastRadius>,
        Option<DeferredAttributionGap>,
    )> {
        let min_confidence = devmap_store::checked_min_confidence(req.min_confidence)?;
        // The direction is the view's, not a second argument that could
        // disagree with it. A reversed walk over a forward index answers
        // plausibly and wrongly rather than failing, so the two are not
        // separable here.
        let reverse = devmap_analyze::traversal::GraphIndex::reverse(direction);
        let target = req.query.trim();
        // Read once, before either exit below can return without it, and from
        // the index rather than from the store: a walk over a corpus with a
        // hole in it is a lower bound whether it found a start or not, and
        // "no indexed traversal start" is a much weaker statement when the file
        // the symbol lives in was never read.
        //
        // The corpus half only. Whether unattributed calls touch this answer
        // is asked of the nodes the walk reached, below — see
        // `radius_attribution_gap`.
        let coverage_gap = analysis_status_gap(index.analysis());
        let starts = match precomputed_starts {
            Some(starts) => starts,
            None => indexed_traversal_starts(index, target, reverse, min_confidence, &self.cancel)?,
        };
        // P2.7a. The corpus-level marker above cannot see this: a `.tf` beside
        // Python hides no Python caller, so the analysis stays `Ok` — and then
        // `impact` on the `.tf` symbol itself answered `total: 0, Available`
        // for a file whose calls were never looked for. With no start, the file
        // the query names is the only one there is to ask about.
        let call_blind = if starts.is_empty() {
            self.call_blind_starts_with_summary(query_file(target), summary)?
        } else {
            self.call_blind_starts_with_summary(
                starts.iter().map(|(_, file)| file.as_str()),
                summary,
            )?
        };
        let start: Vec<String> = starts.iter().map(|(symbol, _)| symbol.clone()).collect();
        if start.is_empty() {
            // An indexed symbol with no edge on this side is a leaf, not a
            // miss. `neighbors seed_for_repeat` answered its callees
            // `Unavailable: no indexed traversal start` for a function the
            // store holds and that calls nothing — "I could not look" where the
            // honest answer is "I looked: nothing" — while its callers, found
            // through the containment edge on the other side, answered fine.
            // The other side of the index is the existence check: a symbol it
            // names is indexed.
            //
            // "I looked: nothing" is only true where the looking was whole, so
            // the refusal below stands for a call-blind target (nothing looked
            // for its calls), for a file-shaped target, and for a symbol whose
            // file did not parse `Clean` — a call inside an error region is
            // one extraction never saw.
            let is_symbol = !matches!(
                crate::query_match::classify(target),
                crate::query_match::StartQuery::Path(_) | crate::query_match::StartQuery::Nothing
            );
            let indexed_in = if is_symbol && call_blind.reason().is_none() {
                match precomputed_opposite_starts {
                    Some(starts) => starts.to_vec(),
                    None => indexed_traversal_starts(index, target, !reverse, 0.0, &self.cancel)?,
                }
            } else {
                Vec::new()
            };
            // A symbol whose every call went unbound has no outbound edge, so
            // it is no start for a walk toward callees — and its unbound calls
            // are exactly what this answer cannot show. Ask about the resolved
            // symbol(s) when known, falling back to the query text. (Toward
            // callers, `attach_unresolved_namesakes` asks.)
            let start_gap = if reverse {
                (None, None)
            } else {
                let named: Option<(RadiusSide, BTreeSet<(String, String)>)> =
                    if !indexed_in.is_empty() {
                        Some((RadiusSide::Callees, indexed_in.iter().cloned().collect()))
                    } else {
                        match crate::query_match::classify(target) {
                            crate::query_match::StartQuery::Qualified { file, .. } => Some((
                                RadiusSide::Callees,
                                BTreeSet::from([(target.to_string(), file.to_string())]),
                            )),
                            crate::query_match::StartQuery::Path(path) => Some((
                                RadiusSide::FileCallees,
                                BTreeSet::from([(path.to_string(), path.to_string())]),
                            )),
                            crate::query_match::StartQuery::Symbol(_)
                            | crate::query_match::StartQuery::Nothing => None,
                        }
                    };
                let (start_gap, deferred_start) = match named {
                    Some((side, keys)) if defer_attribution => (
                        None,
                        Some(DeferredAttributionGap {
                            side,
                            reached: keys,
                            trailing_caveat: None,
                        }),
                    ),
                    Some((side, keys)) => (
                        self.radius_attribution_gap_with_summary(
                            index.generation(),
                            index.analysis(),
                            &keys,
                            side,
                            summary,
                        )?,
                        None,
                    ),
                    None => (None, None),
                };
                (start_gap, deferred_start)
            };
            let (start_gap, deferred_start) = start_gap;
            // A leaf read whole reached only itself, so the corpus half is
            // scoped to it as any walk's is; a target that could not be looked
            // at keeps the corpus half whole.
            let unscoped_gap =
                devmap_analyze::combine_reasons(coverage_gap.clone(), start_gap.clone());
            let files: BTreeSet<&str> = indexed_in.iter().map(|(_, file)| file.as_str()).collect();
            // The files `call_blind` already read, when the target named its
            // file; a bare name is resolved to files only now, and read once.
            let checked = if files.iter().all(|file| call_blind.clean.contains(*file)) {
                call_blind.clean.clone()
            } else {
                self.call_blind_starts_with_summary(files.iter().copied(), summary)?
                    .clean
            };
            let read_whole = !files.is_empty() && files.iter().all(|file| checked.contains(*file));
            if read_whole {
                let leaf: BTreeSet<(String, String)> = indexed_in.iter().cloned().collect();
                let coverage_gap = devmap_analyze::combine_reasons(
                    self.radius_corpus_gap(
                        index.generation(),
                        index.analysis(),
                        &leaf,
                        if reverse {
                            RadiusSide::Callers
                        } else {
                            RadiusSide::Callees
                        },
                        coverage_gap,
                    )?,
                    start_gap,
                );
                let (edges, rungs) = crate::rung::narrow(Vec::new(), min_rung);
                let mut response = budget_take(edges, req.token_budget, |_| EDGE_TOKENS);
                response.rungs = Some(rungs);
                if access_modes.is_some() {
                    response.access_accounting = Some(crate::access::AccessAccounting {
                        truncated: coverage_gap.is_some(),
                        ..crate::access::AccessAccounting::default()
                    });
                }
                response.walk_incomplete = coverage_gap.clone();
                let bands = band_budget.map(|budget| {
                    blast_radius_from_edges(
                        &[],
                        &[],
                        reverse,
                        req.max_depth.min(MAX_TRAVERSAL_DEPTH),
                        budget,
                        coverage_gap.clone(),
                    )
                });
                return Ok((response, bands, deferred_start));
            }
            let suggestions = match cached_suggestions {
                Some(cached) => cached.to_vec(),
                None => crate::recovery::suggest_symbols_from_edges(index, target, &self.cancel)?,
            };
            let reason = match call_blind.reason() {
                Some(blind) => format!("{target} has no indexed call edges: {blind}"),
                None => {
                    let inline_candidates =
                        &suggestions[..suggestions.len().min(MAX_NEAR_MATCH_CANDIDATES)];
                    symbol_not_indexed_reason(target, inline_candidates)
                }
            };
            let (_, hint) = crate::recovery::symbol_miss_hint(
                target,
                suggestions,
                call_blind.reason().as_deref(),
            );
            let coverage_gap = unscoped_gap;
            let mut response = unavailable_response(ResolutionAvailability::Unavailable {
                reason: reason.clone(),
            });
            response.walk_incomplete = coverage_gap.clone();
            response.recovery = Some(hint.clone());
            // "Nothing looked" and "nothing was found" must not render alike on
            // either half: the bands go out `Unavailable` with the target named,
            // never as a radius of zero.
            let bands = band_budget.map(|_| BlastRadius {
                seeds: Vec::new(),
                unmatched_targets: vec![target.to_string()],
                layers: {
                    let mut layers =
                        unavailable_response(ResolutionAvailability::Unavailable { reason });
                    layers.walk_incomplete = coverage_gap.clone();
                    layers.recovery = Some(hint);
                    layers
                },
                seeds_total: 0,
                seeds_omitted: 0,
                total_impacted: 0,
                nodes_omitted: 0,
                next_cursor: None,
            });
            return Ok((response, bands, deferred_start));
        }
        // `traverse_indexed` is bounded by `max_nodes`/`max_depth` and does not
        // itself consult the flag; checking on either side of it keeps an
        // abandoned request from paying for the sort and the budgeting that
        // follow.
        self.cancel.check()?;
        let max_depth = req.max_depth.min(MAX_TRAVERSAL_DEPTH);
        let max_nodes = TRAVERSAL_MAX_NODES;
        let walk = traverse_graph_indexed(
            &start,
            direction,
            TraversalLimits {
                max_depth,
                max_nodes,
            },
        );
        self.cancel.check()?;
        let mut traversed = indexed_traversed_edges(index, &walk, min_confidence, &self.cancel)?;
        sort_traversed_edges_by_hop_depth(&mut traversed, &walk.node_depths, reverse);
        // After the sort, so that a walk over more files than the hydration
        // budget holds reads the nearest ones.
        let (traversed, mut access_accounting, hydration_note) =
            self.narrow_by_access(traversed, access_modes)?;
        let node_depths = compute_node_depths(&start, &traversed, reverse);
        // Before the budget, deliberately: a floor applied to the packed slice
        // would report a distribution of whatever happened to fit, and would
        // spend the budget on edges it was about to discard.
        let (traversed, rungs) = crate::rung::narrow(traversed, min_rung);
        let reached = reached_by(starts.into_iter().collect(), &traversed);
        let side = if reverse {
            RadiusSide::Callers
        } else {
            RadiusSide::Callees
        };
        // Up to here `coverage_gap` is the corpus half alone (the start-less
        // exits above returned), so it is scoped to what this walk reached.
        let corpus_gap = self.radius_corpus_gap(
            index.generation(),
            index.analysis(),
            &reached,
            side,
            coverage_gap,
        )?;
        let (attribution_gap, deferred) = if defer_attribution {
            (
                None,
                Some(DeferredAttributionGap {
                    side,
                    reached,
                    trailing_caveat: call_blind.honesty_caveat(),
                }),
            )
        } else {
            (
                self.radius_attribution_gap_with_summary(
                    index.generation(),
                    index.analysis(),
                    &reached,
                    side,
                    summary,
                )?,
                None,
            )
        };
        let coverage_gap = devmap_analyze::combine_reasons(corpus_gap, attribution_gap);
        // Also before the budget, and for the same reason: the bands describe
        // the population the walk reached, not the slice that fitted. They are
        // built from `traversed` rather than from `walk.traversed_edges` so that
        // every banded node is an endpoint of an edge this answer measured —
        // the two halves partition one set, and a node can appear in one and not
        // the other only if the budgeter trimmed it, which the budgeter counts.
        let walk_stop_reason = walk.stop.reason(max_depth, max_nodes);
        let unrecorded_note = access_accounting
            .as_ref()
            .and_then(crate::access::unrecorded_reason);
        let mut honesty =
            crate::honesty::HonestySummary::from_traversal_stop(&walk.stop, max_depth, max_nodes);
        if let Some(gap) = coverage_gap {
            honesty.push_coverage_gap(crate::honesty::HonestyCategory::CoverageGap, None, gap);
        }
        // A deferred attribution carries the call-blind caveat with it, so it
        // lands after the batched attribution note, as it would inline.
        if !defer_attribution {
            if let Some(caveat) = call_blind.honesty_caveat() {
                honesty.push(caveat);
            }
        }
        for note in unrecorded_note.into_iter().chain(hydration_note) {
            honesty.push_coverage_gap(crate::honesty::HonestyCategory::CoverageGap, None, note);
        }
        let incomplete = honesty.legacy_walk_incomplete();
        // Refused rather than qualified only when nothing was measured: every
        // start is call-blind *and* the walk found nothing. A bare name that
        // also matched a Python symbol has a real half, and an answer with
        // edges in it is evidence, so both keep `Available` and carry the
        // reason instead.
        let refuse_empty = call_blind
            .reason()
            .filter(|_| call_blind.every_start_is_blind() && traversed.is_empty());
        let mut bands = band_budget.map(|budget| {
            let mut radius = blast_radius_from_edges_paginated(
                &start,
                &traversed,
                reverse,
                max_depth,
                budget,
                None,
                band_cursor,
                index.generation(),
            );
            radius.layers.merge_honesty(honesty.clone());
            radius
        });
        let (stratified, omitted_by_depth) = stratify_edges_by_depth(
            traversed,
            &node_depths,
            reverse,
            max_depth,
            req.token_budget,
            EDGE_TOKENS,
            DepthQuotaConfig::default(),
        );
        if !omitted_by_depth.is_empty() {
            honesty.record_omitted_by_depth(omitted_by_depth);
        }
        let mut response = budget_take(stratified, req.token_budget, |_| EDGE_TOKENS);
        response.rungs = Some(rungs);
        if let Some(accounting) = access_accounting.as_mut() {
            accounting.truncated |= response.truncated || walk_stop_reason.is_some();
        }
        response.access_accounting = access_accounting;
        // Two independent qualifications, composed rather than ranked.
        //
        // The budgeter counts what it received. When the walk itself stopped
        // early, `total` is the size of a partial answer and `truncated: false`
        // is a claim the walk never earned — this is where `impact` said "here
        // is the blast radius" after visiting three levels of a deeper graph.
        //
        // The second is about the graph rather than the walk: a traversal that
        // ran to completion over a corpus whose call extraction did not cover
        // every file has searched everything *it has*, which is not the same as
        // everything there is. `impact` returning an empty list is the reading
        // that gets a live symbol deleted, and it read identically in both
        // cases. The disclosure rides on the index so it describes the same
        // generation the edges came from.
        //
        // The third is about the start itself (P2.7a): see `refuse_empty`.
        response.honesty = honesty;
        response.walk_incomplete = incomplete;
        if let Some(reason) = refuse_empty {
            response.resolution = ResolutionAvailability::Unavailable {
                reason: reason.clone(),
            };
            if let Some(bands) = bands.as_mut() {
                bands.layers.resolution = ResolutionAvailability::Unavailable { reason };
            }
        }
        Ok((response, bands, deferred))
    }

    /// Which of `files` a grammar read in a language with no call extractor,
    /// by [`devmap_extract::model::is_call_blind`] — the predicate `dead`
    /// prices the same files with.
    ///
    /// Read through [`Store::latest_file`], as `explore` reads a definition's
    /// language, so a daemon commit between the edge load and this read can
    /// describe the path one generation later. The language of a path cannot
    /// change between generations; its engine can only if the file was edited,
    /// which a re-ask observes.
    ///
    /// Bounded: at most [`MAX_CALL_BLIND_FILES_CHECKED`] distinct files are
    /// read, and the rest are counted as unchecked rather than as clean — a
    /// capped check must not read as one that found nothing.
    fn call_blind_starts<'f>(
        &self,
        files: impl IntoIterator<Item = &'f str>,
    ) -> anyhow::Result<CallBlindStarts> {
        self.call_blind_starts_with_summary(files, None)
    }

    fn call_blind_starts_with_summary<'f>(
        &self,
        files: impl IntoIterator<Item = &'f str>,
        summary: Option<&devmap_store::GenerationSummarySnapshot>,
    ) -> anyhow::Result<CallBlindStarts> {
        let distinct: BTreeSet<&str> = files.into_iter().collect();
        let mut starts = CallBlindStarts {
            unchecked: distinct.len().saturating_sub(MAX_CALL_BLIND_FILES_CHECKED),
            ..CallBlindStarts::default()
        };
        for path in distinct.into_iter().take(MAX_CALL_BLIND_FILES_CHECKED) {
            self.cancel.check()?;
            if let Some(summary) = summary {
                if let Some(stacked) = self.stacked {
                    match stacked.overlay_file_override(path) {
                        crate::stacked::OverlayFileOverride::Tombstoned
                        | crate::stacked::OverlayFileOverride::InvalidPath => {
                            starts.checked += 1;
                        }
                        crate::stacked::OverlayFileOverride::Added(ext) => {
                            starts.record(
                                &ext.file_path,
                                &ext.language,
                                &ext.engine,
                                &ext.parse_outcome,
                            );
                        }
                        crate::stacked::OverlayFileOverride::FallbackBase(normalized) => {
                            if let Some(meta) = summary.file_meta(&normalized) {
                                starts.record_summary(
                                    &normalized,
                                    meta.language,
                                    meta.is_clean,
                                    meta.is_call_blind,
                                );
                            } else {
                                starts.checked += 1;
                            }
                        }
                    }
                    continue;
                }
                if let Some(meta) = summary.file_meta(path) {
                    starts.record_summary(path, meta.language, meta.is_clean, meta.is_call_blind);
                } else {
                    starts.checked += 1;
                }
                continue;
            }
            let Some(file) = self.latest_file(path)? else {
                starts.checked += 1;
                continue;
            };
            starts.record(
                &file.path,
                &file.language,
                &file.engine,
                &file.parse_outcome,
            );
        }
        Ok(starts)
    }

    /// Definitions matching `query`, each with its source, both call-graph
    /// directions, and one layered blast radius over all of them.
    ///
    /// Replaces the Python `CodeIntelQueryEngine.explore`, which loaded the
    /// whole graph into process memory and walked it there. Three contract
    /// repairs came with the move, all of them in the direction of not
    /// overclaiming:
    ///
    /// * **Ranked before truncated (R7).** Python concatenated exact and
    ///   partial name matches and sliced `[:limit]`, so which definitions
    ///   survived depended on node order in the store rather than on relevance.
    ///   Here the FTS hits are scored and sorted first, and the cut is the
    ///   budgeter's.
    /// * **A snippet that could not be read is not an empty snippet (Class A).**
    ///   Python returned `""` for a file it could not open and `""` for a
    ///   zero-length span. `source_unavailable_reason` separates them.
    /// * **One edge load, not `2n + 1`.** See [`Self::traverse_over`].
    ///
    /// `limit` caps the definitions considered; the budget decides how many of
    /// those are actually packed. Both are reported, and `definitions.total` is
    /// the measured index-wide match count either way.
    pub fn explore(
        &self,
        query: &str,
        limit: usize,
        token_budget: u32,
        min_confidence: f32,
        max_depth: usize,
    ) -> anyhow::Result<ExploreReport> {
        self.explore_filtered(query, limit, token_budget, min_confidence, max_depth, None)
    }

    /// [`Self::explore`] over the files and kinds `filter` admits.
    ///
    /// `definitions.total` is the filtered match count. `scope` echoes the
    /// filter, and is absent when the caller narrowed nothing.
    pub fn explore_filtered(
        &self,
        query: &str,
        limit: usize,
        token_budget: u32,
        min_confidence: f32,
        max_depth: usize,
        filter: Option<&crate::scope::NameQueryFilter>,
    ) -> anyhow::Result<ExploreReport> {
        self.explore_filtered_with_cursor(
            query,
            limit,
            token_budget,
            min_confidence,
            max_depth,
            filter,
            None,
        )
    }

    /// [`Self::explore_filtered`] with deterministic pagination of
    /// `blast_radius` depth bands via `cursor`.
    #[allow(clippy::too_many_arguments)]
    pub fn explore_filtered_with_cursor(
        &self,
        query: &str,
        limit: usize,
        token_budget: u32,
        min_confidence: f32,
        max_depth: usize,
        filter: Option<&crate::scope::NameQueryFilter>,
        cursor: Option<&BlastBandCursor>,
    ) -> anyhow::Result<ExploreReport> {
        self.exit(|| {
            self.read_composed(
                || {
                    self.explore_once(
                        query,
                        limit,
                        token_budget,
                        min_confidence,
                        max_depth,
                        filter,
                        cursor,
                    )
                },
                |report, note| {
                    qualify_response(&mut report.definitions, note);
                    qualify_response(&mut report.blast_radius.layers, note);
                    for definition in &mut report.definitions.items {
                        qualify_response(&mut definition.callers, note);
                        qualify_response(&mut definition.callees, note);
                    }
                },
            )
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn explore_once(
        &self,
        query: &str,
        limit: usize,
        token_budget: u32,
        min_confidence: f32,
        max_depth: usize,
        filter: Option<&crate::scope::NameQueryFilter>,
        cursor: Option<&BlastBandCursor>,
    ) -> anyhow::Result<ExploreReport> {
        // Refused here, before the empty-report shapes below can absorb it: a
        // threshold no comparison can evaluate is a bad request, not a
        // repository with nothing in it.
        devmap_store::checked_min_confidence(min_confidence)?;
        validate_blast_cursor_bounds(cursor)?;
        if cursor.and_then(|c| c.generation_id).is_some() {
            let latest = self.store.latest_generation_id()?;
            validate_blast_cursor_generation(cursor, latest)?;
        }
        let budget = explore_budget(token_budget);
        let empty = |reason: String| ExploreReport {
            index_state: IndexState::Ready,
            recovery_action: None,
            query: query.to_string(),
            definitions: unavailable_response(ResolutionAvailability::Unavailable {
                reason: reason.clone(),
            }),
            limit: u32::try_from(limit).unwrap_or(u32::MAX),
            blast_radius: BlastRadius {
                seeds: Vec::new(),
                unmatched_targets: Vec::new(),
                layers: unavailable_response(ResolutionAvailability::Unavailable { reason }),
                seeds_total: 0,
                seeds_omitted: 0,
                total_impacted: 0,
                nodes_omitted: 0,
                next_cursor: None,
            },
            budget,
            scope: None,
        };
        if query.trim().is_empty() {
            return Ok(empty("explore requires a non-empty query".to_string()));
        }

        let page = budget_page_size(budget.definitions);
        let pool = search_rank_pool_size(budget.definitions);
        let snapshot = match self.keyword_page(query, pool, filter)?.into_page() {
            Ok(page) => page,
            Err(reason) => return Ok(empty(reason)),
        };
        let total = snapshot.total;
        let scope = snapshot
            .narrowing
            .as_ref()
            .map(|narrowing| scope_report_from_narrowing(narrowing, snapshot.analysis.as_ref()));
        // No definition, over a generation with holes in it: the name may be
        // declared where nothing was indexed. See `outside_index_reason`.
        let mut unchecked_note = None;
        if total == 0 {
            let outside = self.outside_index_reason(filter, query)?;
            if let Some(reason) = outside.reason {
                return Ok(ExploreReport {
                    scope,
                    ..empty(reason)
                });
            }
            unchecked_note = outside.note;
        }
        let coverage_gap = devmap_analyze::combine_reasons(
            devmap_analyze::combine_reasons(
                search_coverage_gap(analysis_status_gap(snapshot.analysis.as_ref())),
                ranking_coverage_gap(total, pool),
            ),
            unchecked_note,
        );
        let rows = snapshot.rows;
        let repo_root = snapshot.repo_root;
        let lowered = query.to_lowercase();
        // Rank the *rows*, then read files for the survivors only.
        //
        // Scoring needs `name` and `qualified_name`, both already in the row;
        // `hit_from_stored` is what opens a file. Materialising first and
        // cutting afterwards would open one file per candidate — 401 of them at
        // the default budget — in order to keep `limit` of them, which is the
        // amplification `search_semantic` was repaired for.
        let mut scored = rank_symbol_rows(rows, &lowered, &self.cancel)?;
        scored.truncate(limit.min(page));
        // `qualified_name` is carried out of the row before `hit_from_stored`
        // consumes it: the hit keeps only the bare name, and a definition that
        // reported no qualified name would be indistinguishable from one whose
        // language has none.
        let ranked: Vec<(String, SymbolHit)> = scored
            .into_iter()
            .map(|(score, row)| {
                let qualified = row.qualified_name.clone();
                (
                    qualified,
                    hit_from_stored(row, repo_root.as_deref(), budget.definitions, score),
                )
            })
            .collect();

        // Pack the definitions before any edge work: a definition the budget
        // cannot admit must not cost two traversals.
        let shells: Vec<ExploreDefinition> = ranked
            .into_iter()
            .map(|(qualified_name, hit)| ExploreDefinition {
                // `file::name` — the identity every devmap traversal surface
                // already resolves, and the one `graph_query` sends today.
                id: if qualified_name.is_empty() {
                    node_id_of(&hit.file_path, &hit.symbol_name)
                } else {
                    qualified_name.clone()
                },
                qualified_name,
                symbol_name: hit.symbol_name,
                file_path: hit.file_path,
                kind: hit.kind,
                language: None,
                span: hit.span,
                source: hit.source_span,
                source_unavailable_reason: hit.source_unavailable_reason,
                source_omitted_bytes: hit.source_span_omitted_bytes,
                withheld: hit.withheld,
                score: hit.score,
                callers: budget_take(Vec::new(), 0, |_| EDGE_TOKENS),
                callees: budget_take(Vec::new(), 0, |_| EDGE_TOKENS),
            })
            .collect();
        let mut definitions = budget_take(shells, budget.definitions, explore_definition_tokens);
        // `budget_take` counts the page it was handed; the index-wide count is
        // the honest denominator, exactly as `search` reports it.
        definitions.total = total;
        definitions.hidden = definitions.total.saturating_sub(definitions.shown);
        definitions.truncated = definitions.hidden > 0;
        definitions.walk_incomplete = coverage_gap;
        self.cancel.check()?;
        let Some(index) = self.generation_edges()? else {
            validate_blast_cursor_generation(cursor, None)?;
            return Ok(empty("no persisted generation is available".to_string()));
        };
        validate_blast_cursor_generation(cursor, index.generation())?;
        let summary = self.generation_summary(index.generation())?;
        // Looked up only for the definitions that survived the budget, and left
        // `None` when the generation holds no row for the file — a definition
        // whose language was never recorded must not be labelled with a guess.
        for definition in &mut definitions.items {
            definition.language =
                self.definition_language_with_summary(&definition.file_path, summary.as_deref())?;
        }
        // One directed view per direction for the whole fan-out. There are only
        // ever two directions, so there are only ever two views, and each is a
        // borrow of the generation index the store already holds.
        let inbound = index.directed(true, min_confidence);
        let outbound = index.directed(false, min_confidence);
        let per_direction = edges_per_direction(&budget, definitions.shown);
        let mut budget = budget;
        budget.edges_per_direction = per_direction;
        let def_ids: Vec<&str> = definitions
            .items
            .iter()
            .map(|definition| definition.id.as_str())
            .collect();
        let inbound_starts =
            indexed_traversal_starts_batch(&index, &def_ids, true, min_confidence, &self.cancel)?;
        let outbound_starts =
            indexed_traversal_starts_batch(&index, &def_ids, false, min_confidence, &self.cancel)?;
        let mut deferred_slots: Vec<(usize, bool, DeferredAttributionGap)> = Vec::new();
        for ((idx, definition), (in_starts, out_starts)) in definitions
            .items
            .iter_mut()
            .enumerate()
            .zip(inbound_starts.iter().zip(outbound_starts.iter()))
        {
            self.cancel.check()?;
            let opposite_for_callers = (min_confidence == 0.0).then_some(out_starts.as_slice());
            let opposite_for_callees = (min_confidence == 0.0).then_some(in_starts.as_slice());
            let (callers, callers_deferred) = self.traverse_over_deferred(
                &index,
                &inbound,
                Request {
                    query: definition.id.clone(),
                    token_budget: per_direction,
                    min_confidence,
                    max_depth: 1,
                },
                None,
                None,
                summary.as_deref(),
                Some(in_starts.clone()),
                opposite_for_callers,
            )?;
            definition.callers = callers;
            if let Some(gap) = callers_deferred {
                deferred_slots.push((idx, true, gap));
            }
            let (callees, callees_deferred) = self.traverse_over_deferred(
                &index,
                &outbound,
                Request {
                    query: definition.id.clone(),
                    token_budget: per_direction,
                    min_confidence,
                    max_depth: 1,
                },
                None,
                None,
                summary.as_deref(),
                Some(out_starts.clone()),
                opposite_for_callees,
            )?;
            definition.callees = callees;
            if let Some(gap) = callees_deferred {
                deferred_slots.push((idx, false, gap));
            }
        }
        if !deferred_slots.is_empty() {
            let requests: Vec<(RadiusSide, &BTreeSet<(String, String)>)> = deferred_slots
                .iter()
                .map(|(_, _, gap)| (gap.side, &gap.reached))
                .collect();
            let notes = self.radius_attribution_gaps_batched_with_summary(
                index.generation(),
                index.analysis(),
                &requests,
                summary.as_deref(),
            )?;
            for ((idx, is_callers, gap), note) in deferred_slots.into_iter().zip(notes) {
                let response = if is_callers {
                    &mut definitions.items[idx].callers
                } else {
                    &mut definitions.items[idx].callees
                };
                // Through the honesty summary so `honesty` and the legacy
                // `walk_incomplete` string stay one account, in the same order.
                if let Some(note) = note {
                    response.add_honesty_caveat(crate::honesty::HonestyCaveat::coverage_gap(
                        crate::honesty::HonestyCategory::CoverageGap,
                        None,
                        note,
                    ));
                }
                if let Some(caveat) = gap.trailing_caveat {
                    response.add_honesty_caveat(caveat);
                }
            }
        }

        let seeds: Vec<String> = definitions
            .items
            .iter()
            .map(|definition| definition.id.clone())
            .collect();
        let mut blast_radius = self
            .blast_walk_with_summary(
                &index,
                &seeds,
                max_depth,
                min_confidence,
                summary.as_deref(),
                Some(inbound_starts),
            )?
            .into_radius_paginated(budget.blast_radius, cursor, index.generation());
        if definitions.hidden > 0 {
            qualify_response(&mut blast_radius.layers, &format!(
                "this radius uses {} shown definition(s) of {} matches; omitted definitions may have additional callers",
                definitions.shown, definitions.total,
            ));
        }
        Ok(ExploreReport {
            index_state: IndexState::Ready,
            recovery_action: None,
            query: query.to_string(),
            definitions,
            limit: u32::try_from(limit).unwrap_or(u32::MAX),
            blast_radius,
            budget,
            scope,
        })
    }

    /// Test files reachable through the inbound blast radius of `targets`.
    ///
    /// Replaces the Python `CodeIntelQueryEngine.affected_tests`. Two things
    /// changed with the move. Each test file carries the **distance** at which
    /// the walk first reached it, and the list is ranked nearest-first before
    /// truncation, so a budget-trimmed answer keeps the tests most likely to
    /// break; Python sorted alphabetically and had no cap at all. And a target
    /// that matched nothing is named in `blast_radius.unmatched_targets`
    /// instead of silently contributing no seeds — a typo used to come back as
    /// "no affected tests", which is the flattering reading of "we did not
    /// look".
    pub fn affected_tests(
        &self,
        targets: &[String],
        token_budget: u32,
        min_confidence: f32,
        max_depth: usize,
    ) -> anyhow::Result<AffectedTestsReport> {
        self.exit(|| {
            self.affected_tests_inner(targets, token_budget, min_confidence, max_depth, None, None)
        })
    }

    /// [`Self::affected_tests`] with deterministic pagination of
    /// `blast_radius` depth bands via `cursor`.
    pub fn affected_tests_with_cursor(
        &self,
        targets: &[String],
        token_budget: u32,
        min_confidence: f32,
        max_depth: usize,
        cursor: Option<&BlastBandCursor>,
    ) -> anyhow::Result<AffectedTestsReport> {
        self.exit(|| {
            self.affected_tests_inner(
                targets,
                token_budget,
                min_confidence,
                max_depth,
                None,
                cursor,
            )
        })
    }

    /// [`Self::affected_tests`] with a caller-preloaded set from
    /// [`Self::latest_test_entry_symbols`], avoiding repeated store reads when
    /// chunking large target sets.
    pub fn affected_tests_with_symbols(
        &self,
        targets: &[String],
        token_budget: u32,
        min_confidence: f32,
        max_depth: usize,
        test_symbols: &std::collections::HashSet<String>,
    ) -> anyhow::Result<AffectedTestsReport> {
        self.exit(|| {
            self.affected_tests_inner(
                targets,
                token_budget,
                min_confidence,
                max_depth,
                Some(test_symbols),
                None,
            )
        })
    }

    /// The body both public `affected_tests` answers share. It does not stamp
    /// the store's verdict itself: each public caller wraps it in
    /// [`Self::exit`], so the one-exit guard can see that it leaves through it.
    fn affected_tests_inner(
        &self,
        targets: &[String],
        token_budget: u32,
        min_confidence: f32,
        max_depth: usize,
        preloaded_test_symbols: Option<&std::collections::HashSet<String>>,
        cursor: Option<&BlastBandCursor>,
    ) -> anyhow::Result<AffectedTestsReport> {
        devmap_store::checked_min_confidence(min_confidence)?;
        validate_blast_cursor_bounds(cursor)?;
        let layer_budget = token_budget / 2;
        let list_budget = token_budget.saturating_sub(layer_budget);
        let empty_report = |reason: String| {
            let tests = unavailable_response(ResolutionAvailability::Unavailable {
                reason: reason.clone(),
            });
            let blast_radius = BlastRadius {
                seeds: Vec::new(),
                unmatched_targets: targets.to_vec(),
                layers: unavailable_response(ResolutionAvailability::Unavailable {
                    reason: reason.clone(),
                }),
                seeds_total: 0,
                seeds_omitted: 0,
                total_impacted: 0,
                nodes_omitted: 0,
                next_cursor: None,
            };
            let mut completeness = CompositeCompleteness::from_responses([
                ResponseCompleteness::from(&tests),
                ResponseCompleteness::from(&blast_radius.layers),
            ]);
            completeness.push_caveat(crate::honesty::HonestyCaveat::coverage_gap(
                crate::honesty::HonestyCategory::CoverageGap,
                None,
                reason,
            ));
            AffectedTestsReport {
                index_state: IndexState::Ready,
                recovery_action: None,
                completeness,
                targets: targets.to_vec(),
                tests,
                blast_radius,
            }
        };
        let latest_gen = self.store.latest_generation_id()?;
        if latest_gen.is_none() {
            validate_blast_cursor_generation(cursor, None)?;
            return Ok(empty_report(
                "no persisted generation is available".to_string(),
            ));
        }
        validate_blast_cursor_generation(cursor, latest_gen)?;
        if targets.is_empty() {
            return Ok(empty_report(
                "affected_tests requires at least one target".to_string(),
            ));
        }
        if targets.len() > MAX_NEIGHBOR_TARGETS {
            anyhow::bail!(
                "affected accepts at most {} targets, got {}",
                MAX_NEIGHBOR_TARGETS,
                targets.len()
            );
        }

        let Some(index) = self.generation_edges()? else {
            validate_blast_cursor_generation(cursor, None)?;
            return Ok(empty_report(
                "no persisted generation is available".to_string(),
            ));
        };
        validate_blast_cursor_generation(cursor, index.generation())?;
        let walk = self.blast_walk(&index, targets, max_depth, min_confidence)?;
        // A test is a symbol in a test file or one a test runner invokes, so a
        // `#[test] fn` beside the code it tests is named too; its file is the
        // entry's `path`, like any other test's.
        let loaded_test_symbols;
        let test_symbols = match preloaded_test_symbols {
            Some(preloaded) => preloaded,
            None => {
                loaded_test_symbols = self.latest_test_entry_symbols()?;
                &loaded_test_symbols
            }
        };

        // Derived from the *complete* walk, never from the budgeted layers.
        // Reading the presentation back would drop every test whose band the
        // token budget trimmed, and the shortfall would be invisible: the test
        // list's own counters would report a complete answer over a set that
        // had already been cut. The bands are also sampled for display at
        // `BLAST_LAYER_NODE_SAMPLE`, which would hide the 51st caller in a band
        // for the same reason.
        //
        // Depth 0 is the seed band: a target that is itself in a test file
        // counts as an affected test.
        let mut nearest: BTreeMap<String, (usize, BTreeSet<String>)> = BTreeMap::new();
        for (symbol, file) in &walk.seeds {
            record_test_hit(&mut nearest, test_symbols, symbol, file, 0);
        }
        for band in &walk.bands {
            for (symbol, file) in &band.members {
                record_test_hit(&mut nearest, test_symbols, symbol, file, band.depth);
            }
        }

        let mut tests: Vec<AffectedTest> = nearest
            .into_iter()
            .map(|(path, (depth, symbols))| AffectedTest {
                path,
                depth,
                reached_symbols: u32::try_from(symbols.len()).unwrap_or(u32::MAX),
                symbols: symbols.into_iter().take(AFFECTED_SYMBOL_SAMPLE).collect(),
            })
            .collect();
        // Nearest first, then alphabetically — ranked before the budgeter cuts.
        tests.sort_by(|a, b| a.depth.cmp(&b.depth).then_with(|| a.path.cmp(&b.path)));
        let mut response = budget_take(tests, list_budget, affected_test_tokens);
        if let Some(reason) = walk.unavailable_reason() {
            if walk.unresolved_seeds || response.items.is_empty() {
                response.resolution = ResolutionAvailability::Unavailable { reason };
            }
        } else if walk.every_start_is_blind && response.items.is_empty() {
            let detail = walk
                .call_blind_caveat
                .as_ref()
                .map(|caveat| caveat.message())
                .unwrap_or("target is in a language with no call extractor");
            response.resolution = ResolutionAvailability::Unavailable {
                reason: format!(
                    "{} has no measured affected tests: {detail}",
                    targets.join(", ")
                ),
            };
        }
        // Nothing matched: the same next step `impact` gives for a miss, so a
        // typo comes back with the names it was closest to.
        if walk.unresolved_seeds && !walk.every_start_is_blind {
            let label = walk.unmatched.first().or(targets.first());
            if let Some(label) = label {
                let suggestions =
                    crate::recovery::suggest_symbols_from_edges(&index, label, &self.cancel)?;
                let (_, hint) = crate::recovery::symbol_miss_hint(label, suggestions, None);
                response.recovery = Some(hint);
            }
        }
        // A test list derived from a walk that stopped early is a lower bound,
        // and the counters above cannot say so — they describe the budget.
        response.merge_honesty(walk.honesty_summary());
        let blast_radius = walk.into_radius_paginated(layer_budget, cursor, index.generation());
        let completeness = CompositeCompleteness::from_responses([
            ResponseCompleteness::from(&response),
            ResponseCompleteness::from(&blast_radius.layers),
        ]);
        Ok(AffectedTestsReport {
            index_state: IndexState::Ready,
            recovery_action: None,
            completeness,
            targets: targets.to_vec(),
            tests: response,
            blast_radius,
        })
    }

    /// Inbound reachability from `targets`, banded by distance.
    ///
    /// [`traverse_graph`] answers *what* is reachable and [`Response`] carries
    /// how much of that fit; neither carries *how far*, and `TraversalResult`
    /// does not expose per-node depth. So the banding is done here, over the
    /// same edge set, under the same `max_nodes` bound, and it reports the same
    /// kind of incompleteness reason — a blast radius that stopped at the cap
    /// must not read like one that ran out of graph.
    ///
    /// Returns the **complete** walk. Sampling and token budgeting happen in
    /// [`BlastWalk::into_radius`], at the presentation boundary, so anything
    /// derived from the walk — the affected-test list — sees everything the
    /// walk reached rather than what a budget left of it.
    fn blast_walk(
        &self,
        index: &GenerationEdges,
        targets: &[String],
        max_depth: usize,
        min_confidence: f32,
    ) -> anyhow::Result<BlastWalk> {
        let summary = self.generation_summary(index.generation())?;
        self.blast_walk_with_summary(
            index,
            targets,
            max_depth,
            min_confidence,
            summary.as_deref(),
            None,
        )
    }

    fn blast_walk_with_summary(
        &self,
        index: &GenerationEdges,
        targets: &[String],
        max_depth: usize,
        min_confidence: f32,
        summary: Option<&devmap_store::GenerationSummarySnapshot>,
        precomputed_starts: Option<Vec<Vec<(String, String)>>>,
    ) -> anyhow::Result<BlastWalk> {
        let min_confidence = devmap_store::checked_min_confidence(min_confidence)?;
        let depth_cap = max_depth.min(MAX_TRAVERSAL_DEPTH);
        let mut seed_set: BTreeSet<(String, String)> = BTreeSet::new();
        let mut unmatched: Vec<String> = Vec::new();
        let repo_root = self.latest_repo_root()?;
        let normalized: Vec<String> = targets
            .iter()
            .map(|t| crate::path_norm::normalize_query_target(t, repo_root.as_deref()))
            .collect();
        let resolved_starts = match precomputed_starts {
            Some(starts) => starts,
            None => {
                let target_refs: Vec<&str> = normalized.iter().map(|t| t.trim()).collect();
                indexed_traversal_starts_batch(
                    index,
                    &target_refs,
                    true,
                    min_confidence,
                    &self.cancel,
                )?
            }
        };
        let mut unmatched_files: Vec<&str> = Vec::new();
        for ((target, norm), matched) in targets.iter().zip(&normalized).zip(resolved_starts) {
            if matched.is_empty() {
                unmatched.push(target.clone());
                if let Some(file) = query_file(norm.trim()) {
                    unmatched_files.push(file);
                }
                continue;
            }
            seed_set.extend(matched);
        }
        let call_blind = self.call_blind_starts_with_summary(
            seed_set
                .iter()
                .map(|(_, file)| file.as_str())
                .chain(unmatched_files),
            summary,
        )?;
        let starts_dropped = seed_set.len().saturating_sub(TRAVERSAL_MAX_NODES);
        let seeds: Vec<(String, String)> = seed_set.into_iter().take(TRAVERSAL_MAX_NODES).collect();
        let mut walk = BlastWalk {
            seeds,
            unmatched,
            bands: Vec::new(),
            total_impacted: 0,
            stop: TraversalStop {
                starts_dropped,
                ..TraversalStop::default()
            },
            depth_cap,
            unresolved_seeds: false,
            // The corpus half; the reached radius adds its own below.
            coverage_gap: analysis_status_gap(index.analysis()),
            attribution_gap: None,
            call_blind_caveat: call_blind.honesty_caveat(),
            call_blind_refusal: None,
            every_start_is_blind: call_blind.every_start_is_blind(),
        };
        if walk.seeds.is_empty() {
            walk.unresolved_seeds = true;
            if let Some(blind) = call_blind.reason() {
                walk.call_blind_refusal = Some(format!(
                    "{} has no indexed call edges: {blind}",
                    targets.join(", ")
                ));
            }
            return Ok(walk);
        }

        // The inbound edges of one node, in the generation's own order, at or
        // above the floor. Two thresholds for the same reason
        // `indexed_traversed_edges` applies two: `admits` is the store's
        // rounded comparison for what exists, the plain compare is the one this
        // walk applied before an index existed, and an edge can pass one and
        // fail the other. The whole-generation `BTreeMap` this replaced was
        // rebuilt per call, which is the cost the index exists to remove.
        let admits =
            |id| index.admits(id, min_confidence) && index.confidence(id) >= min_confidence;

        let mut visited: BTreeSet<String> = walk
            .seeds
            .iter()
            .map(|(symbol, _)| symbol.clone())
            .collect();
        let mut node_conf: BTreeMap<String, f32> = walk
            .seeds
            .iter()
            .map(|(symbol, _)| (symbol.clone(), 1.0_f32))
            .collect();
        let mut frontier: Vec<String> = visited.iter().cloned().collect();
        let mut checked = 0usize;
        for depth in 1..=depth_cap {
            self.cancel.check()?;
            let mut members: BTreeSet<(String, String)> = BTreeSet::new();
            let mut seen: BTreeSet<String> = BTreeSet::new();
            let mut band_confidences: BTreeMap<String, f32> = BTreeMap::new();
            let mut lowest: Option<f32> = None;
            for node in &frontier {
                let parent_conf = node_conf.get(node).copied().unwrap_or(1.0);
                for id in index.into_target_symbol(node).iter().copied() {
                    self.cancel.check_every(checked)?;
                    checked = checked.wrapping_add(1);
                    if !admits(id) {
                        continue;
                    }
                    let source_symbol = index.source_symbol(id);
                    if visited.contains(source_symbol) {
                        continue;
                    }
                    let edge_conf = index.confidence(id);
                    let path_conf = parent_conf.min(edge_conf);
                    if seen.contains(source_symbol) {
                        band_confidences
                            .entry(source_symbol.to_string())
                            .and_modify(|c| *c = c.max(path_conf))
                            .or_insert(path_conf);
                        continue;
                    }
                    // The cap is a *withholding*, recorded as one. A radius
                    // that stopped at 5,000 nodes must not be readable as one
                    // that ran out of graph.
                    if visited.len() + seen.len() >= TRAVERSAL_MAX_NODES {
                        walk.stop.node_capped = true;
                        continue;
                    }
                    seen.insert(source_symbol.to_string());
                    // The file comes from the edge that actually reached this
                    // node, not from a global symbol-to-file guess: the same
                    // qualified name can appear in two files, and attributing a
                    // reached symbol to the wrong one puts the wrong test in
                    // the answer.
                    members.insert((source_symbol.to_string(), index.source_file(id).to_string()));
                    band_confidences.insert(source_symbol.to_string(), path_conf);
                    lowest = Some(match lowest {
                        Some(current) => current.min(edge_conf),
                        None => edge_conf,
                    });
                }
            }
            if seen.is_empty() {
                break;
            }
            walk.total_impacted = walk
                .total_impacted
                .saturating_add(u32::try_from(seen.len()).unwrap_or(u32::MAX));
            for (sym, conf) in &band_confidences {
                node_conf.insert(sym.clone(), *conf);
            }
            walk.bands.push(BlastBand {
                depth,
                members,
                node_confidences: band_confidences,
                lowest_confidence: lowest,
                node_count: u32::try_from(seen.len()).unwrap_or(u32::MAX),
            });
            visited.extend(seen.iter().cloned());
            frontier = seen.into_iter().collect();
        }
        // Also inspect the seed frontier at depth zero. No hops were requested,
        // but a caller must still know whether further reachability was withheld.
        'probe: for node in &frontier {
            self.cancel.check()?;
            for id in index.into_target_symbol(node).iter().copied() {
                self.cancel.check_every(checked)?;
                checked = checked.wrapping_add(1);
                if admits(id) && !visited.contains(index.source_symbol(id)) {
                    walk.stop.depth_capped = walk.bands.len() == depth_cap;
                    break 'probe;
                }
            }
        }
        let reached: BTreeSet<(String, String)> = walk
            .seeds
            .iter()
            .cloned()
            .chain(
                walk.bands
                    .iter()
                    .flat_map(|band| band.members.iter().cloned()),
            )
            .collect();
        let radius = self.radius_attribution_gap_with_summary(
            index.generation(),
            index.analysis(),
            &reached,
            RadiusSide::Callers,
            summary,
        )?;
        // `walk.coverage_gap` holds the corpus half alone until here.
        let corpus = self.radius_corpus_gap(
            index.generation(),
            index.analysis(),
            &reached,
            RadiusSide::Callers,
            walk.coverage_gap.take(),
        )?;
        walk.coverage_gap = corpus;
        walk.attribution_gap = radius;
        if call_blind.every_start_is_blind() && walk.bands.is_empty() {
            if let Some(blind) = call_blind.reason() {
                walk.call_blind_refusal = Some(format!(
                    "{} has no indexed call edges: {blind}",
                    targets.join(", ")
                ));
            }
        }
        Ok(walk)
    }

    /// Symbols the latest generation found nothing calling.
    ///
    /// The answer carries the coverage it was computed over. This list is read
    /// as "delete these", and without a denominator a generation with 4,242
    /// unattributed calls answered in exactly the shape of one with none —
    /// `resolution: Available`, `truncated: false`, and not a word about
    /// either `AnalysisSummary::status` or `unresolved_calls`, the field whose
    /// own documentation says it exists so a reader can tell "nothing calls
    /// this" from "we could not work out what this calls".
    ///
    /// It rides on `walk_incomplete` rather than a wrapper struct because that
    /// is the field this crate already has for "the producer of these items
    /// did not see everything", it is already rendered by the CLI and already
    /// read by `DevMapClient._budgeted`, and a second shape for the same
    /// statement is a second thing for a consumer to miss.
    pub fn dead_symbols(
        &self,
        token_budget: u32,
    ) -> anyhow::Result<Response<devmap_analyze::DeadSymbolReport>> {
        self.dead_symbols_filtered(token_budget, None, 0.0)
    }

    /// [`Self::dead_symbols`] with optional `paths`, `languages`, `kinds`, and
    /// `min_confidence` filters applied in SQL (and `paths`/`languages` applied
    /// to `unreachable_files` and `unwired_candidates`).
    pub fn dead_symbols_filtered(
        &self,
        token_budget: u32,
        filter: Option<&crate::scope::NameQueryFilter>,
        min_confidence: f32,
    ) -> anyhow::Result<Response<devmap_analyze::DeadSymbolReport>> {
        self.dead_symbols_with_options(
            token_budget,
            &DeadQueryOptions {
                filter,
                min_confidence,
                since: None,
                delta: false,
            },
        )
    }

    /// [`Self::dead_symbols_filtered`] extended with `--since <REV>` touched-file
    /// scoping and `--delta` baseline generation comparison.
    pub fn dead_symbols_with_options(
        &self,
        token_budget: u32,
        options: &DeadQueryOptions<'_>,
    ) -> anyhow::Result<Response<devmap_analyze::DeadSymbolReport>> {
        self.exit(|| {
            devmap_store::checked_min_confidence(options.min_confidence)?;
            if options.delta && options.since.is_none() {
                return Err(anyhow::Error::new(InvalidParameter {
                    message: "--delta requires --since <REV> to select a base revision".to_string(),
                }));
            }
            let view = self.view();
            let repo_root = view.latest_repo_root().ok().flatten();
            let head_generation_id = view.latest_generation_id()?;
            let Some(head_gen) = head_generation_id else {
                return Ok(unavailable_response(ResolutionAvailability::Unavailable {
                    reason: "no persisted generation is available".to_string(),
                }));
            };

            let mut explicit_paths: Vec<String> = Vec::new();
            let mut languages: Vec<String> = Vec::new();
            let mut kinds: Vec<String> = Vec::new();
            if let Some(f) = options.filter {
                for raw in f.paths() {
                    let rel = crate::scope::relative_to_root(raw, repo_root.as_deref())?;
                    if !explicit_paths.contains(&rel) {
                        explicit_paths.push(rel);
                    }
                }
                languages = f.languages().to_vec();
                kinds = f.kinds().to_vec();
            }

            let mut delta_basis: Option<crate::model::DeltaBasis> = None;
            let mut effective_paths = explicit_paths.clone();
            let mut empty_touched_scope = false;

            if let Some(since) = options.since {
                let mode = if options.delta {
                    crate::model::DeltaMode::Delta
                } else {
                    crate::model::DeltaMode::Touched
                };
                let mut basis = crate::delta::resolve_delta_basis(
                    self.store,
                    repo_root.as_deref().map(std::path::Path::new),
                    since,
                    mode,
                    Some(head_gen),
                )?;
                if let Some(reason) = basis.delta_incomplete.clone() {
                    let mut resp = budget_take(Vec::new(), token_budget, |_| DEAD_SYMBOL_TOKENS);
                    resp.walk_incomplete = Some(reason);
                    resp.delta_basis = Some(basis);
                    return Ok(resp);
                }
                if mode == crate::model::DeltaMode::Touched {
                    let base_sha = basis.base_sha.as_deref().unwrap_or("");
                    let head_sha = if self.stacked.is_some_and(|s| s.has_delta_changes()) {
                        None
                    } else {
                        self.store.latest_generation_head_sha().ok().flatten()
                    };
                    let root_path = repo_root
                        .as_deref()
                        .map(std::path::Path::new)
                        .expect("repo_root checked by resolve_delta_basis");
                    let mut changed =
                        match crate::delta::git_changed_files(root_path, base_sha, head_sha.as_deref()) {
                            Ok(files) => files,
                            Err(reason) => {
                                basis.delta_incomplete = Some(reason.clone());
                                let mut resp =
                                    budget_take(Vec::new(), token_budget, |_| DEAD_SYMBOL_TOKENS);
                                resp.walk_incomplete = Some(reason);
                                resp.delta_basis = Some(basis);
                                return Ok(resp);
                            }
                        };
                    if !explicit_paths.is_empty() {
                        changed.retain(|p| {
                            explicit_paths
                                .iter()
                                .any(|prefix| devmap_analyze::path_is_under(p, prefix))
                        });
                    }
                    if changed.is_empty() {
                        empty_touched_scope = true;
                    } else {
                        effective_paths = changed;
                    }
                }
                delta_basis = Some(basis);
            }

            if empty_touched_scope {
                let mut resp = budget_take(Vec::new(), token_budget, |_| DEAD_SYMBOL_TOKENS);
                resp.excluded = Some(devmap_analyze::ExcludedPopulation::default());
                resp.dead_clusters = Some(Vec::new());
                resp.unreachable_files = Some(Vec::new());
                resp.unreachable_files_detailed = Some(Vec::new());
                resp.unwired_candidates = Some(Vec::new());
                resp.unwired_candidates_detailed = Some(Vec::new());
                resp.delta_basis = delta_basis;
                return Ok(resp);
            }

            let dead_filter = if effective_paths.is_empty()
                && languages.is_empty()
                && kinds.is_empty()
                && options.min_confidence == 0.0
            {
                None
            } else {
                Some(devmap_store::DeadFilter {
                    paths: effective_paths,
                    languages,
                    kinds,
                    min_confidence: options.min_confidence,
                })
            };

            let is_delta = delta_basis
                .as_ref()
                .is_some_and(|b| b.mode == crate::model::DeltaMode::Delta);
            let limit = if is_delta {
                usize::MAX
            } else {
                (token_budget / DEAD_SYMBOL_TOKENS) as usize + 1
            };
            self.cancel.check()?;
            let page = view.dead_page_filtered(limit, dead_filter.as_ref(), &self.cancel)?;
            let Some(page) = page else {
                return Ok(unavailable_response(ResolutionAvailability::Unavailable {
                    reason: "no persisted generation is available".to_string(),
                }));
            };

            let mut rows = page.rows;
            let mut total_non_exempt = page.total_non_exempt;
            let mut dead_clusters = page.dead_clusters;
            let mut unwired = page.unwired;

            if is_delta {
                let base_gen = delta_basis
                    .as_ref()
                    .and_then(|b| b.base_generation_id)
                    .expect("delta mode checked base_generation_id");
                self.cancel.check()?;
                let Some(base_page) = self.store.dead_page_filtered_for_generation(
                    base_gen,
                    usize::MAX,
                    dead_filter.as_ref(),
                )? else {
                    let reason = format!(
                        "base generation {base_gen} was pruned before delta comparison completed; \
                         rebuild the base revision or omit `--delta`"
                    );
                    if let Some(ref mut basis) = delta_basis {
                        basis.delta_incomplete = Some(reason.clone());
                    }
                    let mut resp = budget_take(Vec::new(), token_budget, |_| DEAD_SYMBOL_TOKENS);
                    resp.walk_incomplete = Some(reason);
                    resp.delta_basis = delta_basis;
                    return Ok(resp);
                };
                rows = crate::delta::diff_dead_rows(rows, &base_page.rows);
                total_non_exempt = rows.len();
                if let (Some(ref mut head_scan), Some(base_scan)) =
                    (&mut dead_clusters, base_page.dead_clusters)
                {
                    if !head_scan.refused_oversized_graph && !base_scan.refused_oversized_graph {
                        head_scan.clusters = crate::delta::diff_dead_clusters(
                            std::mem::take(&mut head_scan.clusters),
                            &base_scan.clusters,
                        );
                        let base_unreach_set: std::collections::HashSet<&str> = base_scan
                            .unreachable_files
                            .iter()
                            .map(String::as_str)
                            .collect();
                        let mut head_unreach_detailed = head_scan.resolved_unreachable_files();
                        head_unreach_detailed
                            .retain(|entry| !base_unreach_set.contains(entry.path.as_str()));
                        head_scan.unreachable_files = head_unreach_detailed
                            .iter()
                            .map(|entry| entry.path.clone())
                            .collect();
                        head_scan.unreachable_files_detailed = head_unreach_detailed;
                    }
                }
                if let (Some(ref mut head_unwired), Some(base_unwired)) =
                    (&mut unwired, base_page.unwired)
                {
                    let base_set: std::collections::HashSet<&str> =
                        base_unwired.paths.iter().map(String::as_str).collect();
                    let mut head_detailed = head_unwired.resolved_candidates();
                    head_detailed.retain(|c| !base_set.contains(c.path.as_str()));
                    head_unwired.paths = head_detailed.iter().map(|c| c.path.clone()).collect();
                    head_unwired.candidates = head_detailed;
                }
            }

            self.locate_dead_evidence(&mut rows)?;
            let mut response = budget_take(rows, token_budget, |_| DEAD_SYMBOL_TOKENS);
            response.excluded = Some(page.excluded);
            response.total = u32::try_from(total_non_exempt)
                .unwrap_or(u32::MAX)
                .max(response.shown);
            response.hidden = response.total.saturating_sub(response.shown);
            response.truncated = response.hidden > 0;
            response.walk_incomplete = analysis_coverage_gap(page.analysis.as_ref());
            self.note_failed_parses(&mut response)?;
            if let Some(scan) = dead_clusters {
                if scan.refused_oversized_graph {
                    response.dead_clusters_incomplete = Some(format!(
                        "the call graph exceeded {} distinct symbols, so no \
                     component scan ran for this generation",
                        devmap_analyze::dead_clusters::DEAD_CLUSTER_MAX_NODES
                    ));
                } else {
                    response.dead_clusters_truncated = scan.truncated_clusters;
                    let unreachable_detailed = scan.resolved_unreachable_files();
                    response.dead_clusters = Some(scan.clusters);
                    response.unreachable_files = Some(scan.unreachable_files);
                    response.unreachable_files_detailed = Some(unreachable_detailed);
                }
            } else {
                response.dead_clusters_incomplete = Some(
                    "component scan was not recorded for this generation; run `devmap build` to compute it"
                        .to_string(),
                );
            }
            let unwired_dropped = self.stacked.and_then(|s| s.unwired_dropped_reason());
            if let Some(reason) = unwired_dropped {
                response.unwired_incomplete = Some(reason);
            } else if let Some(scan) = unwired {
                let detailed = scan.resolved_candidates();
                let paths: Vec<String> = detailed.iter().map(|c| c.path.clone()).collect();
                response.unwired_excluded = Some(scan.excluded());
                response.unwired_candidates = Some(paths);
                response.unwired_candidates_detailed = Some(detailed);
            } else {
                response.unwired_incomplete = Some(
                    "unwired scan was not recorded for this generation; run `devmap build` to compute it"
                        .to_string(),
                );
            }
            response.delta_basis = delta_basis;
            Ok(response)
        })
    }

    /// Turn each unconfirmed row's first-site byte into a line, so a reader
    /// can jump to it.
    ///
    /// Against the file on disk, the way `skeleton` converts spans: the index
    /// keeps no line table. Bounded by the page — each distinct path is read
    /// once — and a file that cannot be read leaves `first_line` empty rather
    /// than guessing, while `first_path` and `first_byte` still say where.
    fn locate_dead_evidence(
        &self,
        rows: &mut [devmap_analyze::DeadSymbolReport],
    ) -> anyhow::Result<()> {
        if rows
            .iter()
            .all(|row| row.evidence.as_ref().and_then(|e| e.first_byte).is_none())
        {
            return Ok(());
        }
        let source_root = self.latest_repo_root()?;
        let mut indexes: BTreeMap<String, Option<LineIndex>> = BTreeMap::new();
        for evidence in rows.iter_mut().filter_map(|row| row.evidence.as_mut()) {
            let (Some(path), Some(byte)) = (evidence.first_path.as_ref(), evidence.first_byte)
            else {
                continue;
            };
            if !indexes.contains_key(path) {
                // One source read per distinct path, each up to
                // `MAX_SOURCE_BYTES`; a caller that has gone is asked first.
                self.cancel.check()?;
                let index = devmap_extract::safe_fs::read_repo_source(
                    source_root.as_deref().map(Path::new),
                    path,
                    devmap_extract::MAX_SOURCE_BYTES,
                )
                .ok()
                .map(|source| LineIndex::new(&source));
                indexes.insert(path.clone(), index);
            }
            evidence.first_line = indexes
                .get(path)
                .and_then(Option::as_ref)
                .map(|index| index.line_at(byte as usize));
        }
        Ok(())
    }

    /// Duplicate bodies in the latest generation.
    ///
    /// Grouping runs here rather than at build time. The signatures are stored
    /// per symbol, so the groups are derivable on demand and never go stale
    /// against the rows they came from — and a build does not pay for a report
    /// most builds have no reader for.
    /// `kind` and `min_nodes` narrow the report; `None` and `0` mean no filter.
    ///
    /// The filters are applied *before* the budget, and that ordering is the
    /// whole contract. Filtering afterwards would narrow a list the budget had
    /// already cut, so `--min-nodes` could never reach past the first page —
    /// and, because re-budgeting the survivors leaves `hidden` at zero, the
    /// subset would be returned as a complete answer. Measured on this
    /// repository: `--kind exact --min-nodes 100` under a 900-token budget
    /// reported "2 groups, not truncated" where the true answer was 29.
    ///
    /// `under` keeps only the groups holding a symbol from that repository-
    /// relative file or directory, and lists every member of each, so the
    /// copy elsewhere is in the answer. It exists because the report is
    /// ranked by body size across the whole corpus: on ojas (2026-10-06) the
    /// default budget showed 48 of 396 groups, and the two copies of a
    /// `step.rs` an auditor asked about were in none of them, with no way to
    /// ask for that file's groups short of paging through all of them.
    pub fn architecture(
        &self,
        query: &crate::architecture::ArchitectureQuery,
    ) -> anyhow::Result<crate::architecture::ArchitectureReport> {
        self.exit(|| {
            self.cancel.check()?;
            let arch = if let Some(stacked) = self.stacked {
                stacked.latest_architecture_with_cancel(&self.cancel)?
            } else {
                self.store.latest_architecture()?
            };
            let Some(arch) = arch else {
                return Ok(crate::architecture::ArchitectureReport::unavailable(
                    "no persisted generation is available",
                ));
            };
            Ok(crate::architecture::build_architecture_report(arch, query))
        })
    }

    pub fn clones(
        &self,
        token_budget: u32,
        kind: Option<devmap_analyze::CloneKind>,
        min_nodes: u32,
        under: Option<&str>,
    ) -> anyhow::Result<CloneReport> {
        self.clones_with_options(
            token_budget,
            &CloneQueryOptions {
                kind,
                min_nodes,
                under,
                ..CloneQueryOptions::default()
            },
        )
    }

    /// Query duplicate and near-duplicate code groups with test-file filtering,
    /// cross-file filtering, Type-3 similarity floor, and symbol/block
    /// granularity controls.
    pub fn clones_with_options(
        &self,
        token_budget: u32,
        options: &CloneQueryOptions<'_>,
    ) -> anyhow::Result<CloneReport> {
        self.exit(|| {
            if !options.min_similarity.is_finite()
                || options.min_similarity <= 0.0
                || options.min_similarity > 1.0
            {
                return Err(anyhow::Error::new(InvalidParameter {
                    message: format!(
                        "clone min_similarity must be a finite number in (0.0, 1.0], got {}",
                        options.min_similarity
                    ),
                }));
            }
            if !options.min_confidence.is_finite()
                || options.min_confidence < 0.0
                || options.min_confidence > 1.0
            {
                return Err(anyhow::Error::new(InvalidParameter {
                    message: format!(
                        "clone min_confidence must be a finite number in [0.0, 1.0], got {}",
                        options.min_confidence
                    ),
                }));
            }
            if options.delta && options.since.is_none() {
                return Err(anyhow::Error::new(InvalidParameter {
                    message: "--delta requires --since <REV> to select a base revision".to_string(),
                }));
            }
            let Some(head_gen) = self.store.latest_generation_id()? else {
                return Ok(CloneReport {
                    index_state: IndexState::Ready,
                    recovery_action: None,
                    groups: unavailable_response(ResolutionAvailability::Unavailable {
                        reason: "no persisted generation is available".to_string(),
                    }),
                    signed_symbols: 0,
                    unsigned_symbols: 0,
                    lsh_buckets_skipped: 0,
                    lsh_candidates_affected: 0,
                    lsh_incomplete: false,
                    delta_basis: None,
                });
            };
            let repo_root = self
                .stacked
                .map(|s| s.worktree_root().to_string_lossy().into_owned())
                .or_else(|| self.latest_repo_root().ok().flatten());

            // Both the candidate read and the grouping cover every signed symbol of
            // the generation before the budget cuts anything.
            self.cancel.check()?;
            let (mut candidates, unsigned) = self.view().latest_clone_candidates()?;
            if matches!(
                options.granularity,
                devmap_analyze::CloneGranularity::Blocks | devmap_analyze::CloneGranularity::All
            ) {
                self.cancel.check()?;
                let blocks = if let Some(stacked) = self.stacked {
                    stacked.latest_clone_block_candidates()?
                } else {
                    self.store.latest_clone_block_candidates()?
                };
                candidates.extend(blocks);
            }
            if !options.include_tests {
                candidates.retain(|candidate| {
                    !devmap_extract::languages::is_test_path(&candidate.file_path)
                });
            }
            self.cancel.check()?;

            // Normalize explicit path prefixes (`under` and `paths`).
            let mut explicit_scopes: Vec<String> = Vec::new();
            let raw_explicit: Vec<&str> = options
                .under
                .into_iter()
                .chain(options.paths.iter().map(String::as_str))
                .collect();
            if !raw_explicit.is_empty() {
                let scope_files = self.latest_scope_inputs()?;
                for raw in raw_explicit {
                    let scope = clone_path_scope(raw, repo_root.as_deref())
                        .map_err(|message| anyhow::Error::new(InvalidParameter { message }))?;
                    let indexed = candidates.iter().any(|candidate| {
                        devmap_analyze::path_is_under(&candidate.file_path, &scope)
                    }) || scope_files.as_ref().is_some_and(|(_, _, files)| {
                        files
                            .iter()
                            .any(|(path, _)| devmap_analyze::path_is_under(path, &scope))
                    });
                    if !indexed {
                        return Err(anyhow::Error::new(InvalidParameter {
                            message: format!(
                                "clone path {raw:?}: no indexed file is under {scope:?}, so a \
                                 report narrowed to it would be empty for want of a file, not for \
                                 want of duplicates; name a repository-relative file or directory \
                                 the index holds"
                            ),
                        }));
                    }
                    if !explicit_scopes.contains(&scope) {
                        explicit_scopes.push(scope);
                    }
                }
            }

            let mut delta_basis: Option<crate::model::DeltaBasis> = None;
            let mut effective_scopes = explicit_scopes.clone();
            let mut empty_touched_scope = false;

            if let Some(since) = options.since {
                let mode = if options.delta {
                    crate::model::DeltaMode::Delta
                } else {
                    crate::model::DeltaMode::Touched
                };
                let mut basis = crate::delta::resolve_delta_basis(
                    self.store,
                    repo_root.as_deref().map(std::path::Path::new),
                    since,
                    mode,
                    Some(head_gen),
                )?;
                if let Some(reason) = basis.delta_incomplete.clone() {
                    let mut groups = budget_take(Vec::new(), token_budget, clone_group_tokens);
                    crate::honesty::HonestyEnvelope::with_freshness(
                        crate::model::SourceFreshness::default(),
                    )
                    .with_coverage_gap(crate::honesty::HonestyCategory::CoverageGap, None, reason)
                    .apply_honesty_to_response(&mut groups);
                    groups.delta_basis = Some(basis.clone());
                    let signed_symbols = candidates.iter().filter(|c| !c.is_block).count();
                    return Ok(CloneReport {
                        index_state: IndexState::Ready,
                        recovery_action: None,
                        groups,
                        signed_symbols,
                        unsigned_symbols: unsigned,
                        lsh_buckets_skipped: 0,
                        lsh_candidates_affected: 0,
                        lsh_incomplete: false,
                        delta_basis: Some(basis),
                    });
                }
                if mode == crate::model::DeltaMode::Touched {
                    let base_sha = basis.base_sha.as_deref().unwrap_or("");
                    let head_sha = if self.stacked.is_some_and(|s| s.has_delta_changes()) {
                        None
                    } else {
                        self.store.latest_generation_head_sha().ok().flatten()
                    };
                    let root_path = repo_root
                        .as_deref()
                        .map(std::path::Path::new)
                        .expect("repo_root checked by resolve_delta_basis");
                    let mut changed =
                        match crate::delta::git_changed_files(root_path, base_sha, head_sha.as_deref()) {
                            Ok(files) => files,
                            Err(reason) => {
                                basis.delta_incomplete = Some(reason.clone());
                                let mut groups =
                                    budget_take(Vec::new(), token_budget, clone_group_tokens);
                                crate::honesty::HonestyEnvelope::with_freshness(
                                    crate::model::SourceFreshness::default(),
                                )
                                .with_coverage_gap(
                                    crate::honesty::HonestyCategory::CoverageGap,
                                    None,
                                    reason,
                                )
                                .apply_honesty_to_response(&mut groups);
                                groups.delta_basis = Some(basis.clone());
                                let signed_symbols =
                                    candidates.iter().filter(|c| !c.is_block).count();
                                return Ok(CloneReport {
                                    index_state: IndexState::Ready,
                                    recovery_action: None,
                                    groups,
                                    signed_symbols,
                                    unsigned_symbols: unsigned,
                                    lsh_buckets_skipped: 0,
                                    lsh_candidates_affected: 0,
                                    lsh_incomplete: false,
                                    delta_basis: Some(basis),
                                });
                            }
                        };
                    if !explicit_scopes.is_empty() {
                        changed.retain(|p| {
                            explicit_scopes
                                .iter()
                                .any(|prefix| devmap_analyze::path_is_under(p, prefix))
                        });
                    }
                    if changed.is_empty() {
                        empty_touched_scope = true;
                    } else {
                        effective_scopes = changed;
                    }
                }
                delta_basis = Some(basis);
            }

            if empty_touched_scope {
                let mut groups = budget_take(Vec::new(), token_budget, clone_group_tokens);
                groups.delta_basis = delta_basis.clone();
                let signed_symbols = candidates.iter().filter(|c| !c.is_block).count();
                return Ok(CloneReport {
                    index_state: IndexState::Ready,
                    recovery_action: None,
                    groups,
                    signed_symbols,
                    unsigned_symbols: unsigned,
                    lsh_buckets_skipped: 0,
                    lsh_candidates_affected: 0,
                    lsh_incomplete: false,
                    delta_basis,
                });
            }

            let include_near =
                options.kind.is_none() || options.kind == Some(devmap_analyze::CloneKind::Near);
            let under_refs: Vec<&str> = effective_scopes.iter().map(String::as_str).collect();
            let summary = devmap_analyze::group_clones_with_options(
                &candidates,
                unsigned,
                devmap_analyze::CloneGroupOptions {
                    min_similarity: options.min_similarity,
                    include_near,
                    cross_file_only: options.cross_file_only,
                    under: &under_refs,
                },
            );
            let min_conf_millis = (options.min_confidence > 0.0)
                .then(|| devmap_extract::model::confidence_millis(options.min_confidence));
            let mut matching: Vec<_> = summary
                .groups
                .into_iter()
                .filter(|group| options.kind.is_none_or(|wanted| group.kind == wanted))
                .filter(|group| group.min_nodes >= options.min_nodes)
                .filter(|group| {
                    min_conf_millis.is_none_or(|min| {
                        devmap_extract::model::confidence_millis(group.confidence) >= min
                    })
                })
                .filter(|group| match options.granularity {
                    devmap_analyze::CloneGranularity::Symbols => !group.is_block,
                    devmap_analyze::CloneGranularity::Blocks => group.is_block,
                    devmap_analyze::CloneGranularity::All => true,
                })
                .collect();

            if delta_basis
                .as_ref()
                .is_some_and(|b| b.mode == crate::model::DeltaMode::Delta)
            {
                let base_gen = delta_basis
                    .as_ref()
                    .and_then(|b| b.base_generation_id)
                    .expect("delta mode checked base_generation_id");
                self.cancel.check()?;
                let Some((mut base_candidates, base_unsigned)) =
                    self.store.clone_candidates_for_generation(base_gen)?
                else {
                    let reason = format!(
                        "base generation {base_gen} was pruned before clone delta comparison completed; \
                         rebuild the base revision or omit `--delta`"
                    );
                    if let Some(ref mut basis) = delta_basis {
                        basis.delta_incomplete = Some(reason.clone());
                    }
                    let mut groups = budget_take(Vec::new(), token_budget, clone_group_tokens);
                    crate::honesty::HonestyEnvelope::with_freshness(
                        crate::model::SourceFreshness::default(),
                    )
                    .with_coverage_gap(crate::honesty::HonestyCategory::CoverageGap, None, reason)
                    .apply_honesty_to_response(&mut groups);
                    groups.delta_basis = delta_basis.clone();
                    return Ok(CloneReport {
                        index_state: IndexState::Ready,
                        recovery_action: None,
                        groups,
                        signed_symbols: summary.signed_symbols,
                        unsigned_symbols: summary.unsigned_symbols,
                        lsh_buckets_skipped: summary.lsh_buckets_skipped,
                        lsh_candidates_affected: summary.lsh_candidates_affected,
                        lsh_incomplete: summary.lsh_incomplete,
                        delta_basis,
                    });
                };
                if matches!(
                    options.granularity,
                    devmap_analyze::CloneGranularity::Blocks
                        | devmap_analyze::CloneGranularity::All
                ) {
                    if let Some(base_blocks) =
                        self.store.clone_block_candidates_for_generation(base_gen)?
                    {
                        base_candidates.extend(base_blocks);
                    }
                }
                if !options.include_tests {
                    base_candidates.retain(|candidate| {
                        !devmap_extract::languages::is_test_path(&candidate.file_path)
                    });
                }
                // Group BASE without path scoping so an existing group that
                // expands into a newly scoped path is classified as `Expanded`
                // rather than `New`.
                let base_summary = devmap_analyze::group_clones_with_options(
                    &base_candidates,
                    base_unsigned,
                    devmap_analyze::CloneGroupOptions {
                        min_similarity: options.min_similarity,
                        include_near,
                        cross_file_only: options.cross_file_only,
                        under: &[],
                    },
                );
                matching = crate::delta::diff_clone_groups(matching, &base_summary.groups);
            }

            let mut groups = budget_take(matching, token_budget, clone_group_tokens);
            let mut envelope = crate::honesty::HonestyEnvelope::with_freshness(
                crate::model::SourceFreshness::default(),
            )
            .with_store_analysis_status(self.store)
            .with_store_pattern_recovered(self.store);
            if summary.lsh_incomplete {
                envelope.push_caveat(crate::honesty::HonestyCaveat::WalkCap {
                    category: crate::honesty::HonestyCategory::CoverageGap,
                    count: Some(summary.lsh_buckets_skipped),
                    message: format!(
                        "LSH near-clone scan skipped {} oversized bucket(s) affecting {} \
                         candidate(s); clone groups are a lower bound",
                        summary.lsh_buckets_skipped, summary.lsh_candidates_affected
                    ),
                });
            }
            envelope.apply_honesty_to_response(&mut groups);
            groups.delta_basis = delta_basis.clone();
            Ok(CloneReport {
                index_state: IndexState::Ready,
                recovery_action: None,
                groups,
                signed_symbols: summary.signed_symbols,
                unsigned_symbols: summary.unsigned_symbols,
                lsh_buckets_skipped: summary.lsh_buckets_skipped,
                lsh_candidates_affected: summary.lsh_candidates_affected,
                lsh_incomplete: summary.lsh_incomplete,
                delta_basis,
            })
        })
    }

    /// Store-backed bloat diagnostics: oversized symbols and god files ranked
    /// by composite risk score combining AST size, confidence-filtered graph
    /// coupling (`Imports`/`Calls` at or above 0.4), and optional git churn.
    ///
    /// Reads symbol spans, `body_nodes`, kinds, and export flags directly from
    /// `payload_nodes` (schema v30) and reports explicit measurement
    /// denominators and churn provenance so unmeasured files never read as
    /// clean.
    pub fn bloat(
        &self,
        token_budget: u32,
        min_nodes: Option<u32>,
        min_bytes: Option<usize>,
        under: Option<&str>,
        include_tests: bool,
    ) -> anyhow::Result<BloatReport> {
        self.exit(|| {
            if min_nodes == Some(0) {
                return Err(anyhow::Error::new(InvalidParameter {
                    message: "min_nodes must be at least 1".to_string(),
                }));
            }
            if min_bytes == Some(0) {
                return Err(anyhow::Error::new(InvalidParameter {
                    message: "min_bytes must be at least 1".to_string(),
                }));
            }
            let view = self.view();
            if view.latest_generation_id()?.is_none() {
                let reason = "no persisted generation is available";
                let oversized_symbols = unavailable_response(ResolutionAvailability::Unavailable {
                    reason: reason.to_string(),
                });
                let god_files = unavailable_response(ResolutionAvailability::Unavailable {
                    reason: reason.to_string(),
                });
                let completeness = CompositeCompleteness::from_responses([
                    ResponseCompleteness::from(&oversized_symbols),
                    ResponseCompleteness::from(&god_files),
                ]);
                return Ok(BloatReport {
                    index_state: IndexState::Ready,
                    recovery_action: None,
                    completeness,
                    oversized_symbols,
                    god_files,
                    total_symbols: 0,
                    measured_symbols: 0,
                    unmeasured_symbols: 0,
                    total_files: 0,
                    unmeasured_files: 0,
                    churn_computed: false,
                    churn_unavailable_reason: reason.to_string(),
                    churn_truncated: false,
                });
            }
            self.cancel.check()?;
            let (mut records, unrecognized) = view.latest_symbol_sizes()?;
            self.cancel.check()?;
            let repo_root = view.latest_repo_root()?;
            let scoped_unrecognized = match under {
                None => unrecognized,
                Some(raw) => {
                    let scope = clone_path_scope(raw, repo_root.as_deref())
                        .map_err(|message| anyhow::Error::new(InvalidParameter { message }))?;
                    let indexed = records
                        .iter()
                        .any(|rec| devmap_analyze::path_is_under(&rec.file_path, &scope))
                        || self.latest_scope_inputs()?.is_some_and(|(_, _, files)| {
                            files
                                .iter()
                                .any(|(path, _)| devmap_analyze::path_is_under(path, &scope))
                        });
                    if !indexed {
                        return Err(anyhow::Error::new(InvalidParameter {
                            message: format!(
                                "bloat path {raw:?}: no indexed file is under {scope:?}, so a \
                                 report narrowed to it would be empty for want of a file, not for \
                                 want of bloat; name a repository-relative file or directory the \
                                 index holds"
                            ),
                        }));
                    }
                    records.retain(|rec| devmap_analyze::path_is_under(&rec.file_path, &scope));
                    0
                }
            };

            let mut edges = Vec::new();
            let corpus_gap = if let Some((_, index)) = self.generation_edges_with_id()? {
                for id in 0..index.len() as u32 {
                    if id & 4095 == 0 {
                        self.cancel.check()?;
                    }
                    // Matches `METRIC_FLOOR_MILLIS` (400) in `devmap_analyze::graph_intel`.
                    if !index.admits(id, 0.4) {
                        continue;
                    }
                    let stored = index.stored_edge(id);
                    if stored.edge_kind != "Imports" && stored.edge_kind != "Calls" {
                        continue;
                    }
                    edges.push(resolved_edge_from_stored(stored)?);
                }
                analysis_status_gap(index.analysis())
            } else {
                analysis_status_gap(None)
            };
            self.cancel.check()?;

            let churn = match repo_root.as_deref() {
                Some(root) => crate::inventory::churn(std::path::Path::new(root)),
                None => devmap_analyze::FileChurn::unavailable(
                    "no repository root was recorded for this generation, so no history was read",
                ),
            };
            self.cancel.check()?;

            let mut thresholds = devmap_analyze::BloatThresholds::default();
            if let Some(nodes) = min_nodes {
                thresholds.min_body_nodes = nodes;
            }
            if let Some(bytes) = min_bytes {
                thresholds.min_symbol_bytes = bytes;
            }
            let summary = devmap_analyze::analyze_bloat_with_context(
                &records,
                scoped_unrecognized,
                &thresholds,
                &edges,
                &churn,
                devmap_analyze::BloatOptions { include_tests },
            );

            let (symbol_budget, file_budget) = if summary.god_files.is_empty() {
                (token_budget, 1)
            } else if summary.oversized_symbols.is_empty() {
                (1, token_budget)
            } else {
                let sym = ((u64::from(token_budget) * 60) / 100).max(1) as u32;
                let file = token_budget.saturating_sub(sym).max(1);
                (sym, file)
            };

            let mut oversized_symbols = budget_take(
                summary.oversized_symbols,
                symbol_budget,
                oversized_symbol_tokens,
            );
            let mut god_files = budget_take(summary.god_files, file_budget, god_file_tokens);
            let churn_caveat = summary.churn_truncated.then_some(
                "git churn history window was truncated; churn counts and bloat scores are a lower bound",
            );
            attach_composite_caveats(&mut oversized_symbols, corpus_gap.as_deref(), churn_caveat);
            attach_composite_caveats(&mut god_files, corpus_gap.as_deref(), churn_caveat);
            let completeness = CompositeCompleteness::from_responses([
                ResponseCompleteness::from(&oversized_symbols),
                ResponseCompleteness::from(&god_files),
            ]);

            Ok(BloatReport {
                index_state: IndexState::Ready,
                recovery_action: None,
                completeness,
                oversized_symbols,
                god_files,
                total_symbols: summary.total_symbols,
                measured_symbols: summary.measured_symbols,
                unmeasured_symbols: summary.unmeasured_symbols,
                total_files: summary.total_files,
                unmeasured_files: summary.unmeasured_files,
                churn_computed: summary.churn_computed,
                churn_unavailable_reason: summary.churn_unavailable_reason,
                churn_truncated: summary.churn_truncated,
            })
        })
    }

    /// Interactive graph intelligence: deduplicated god nodes with symbol size
    /// context, confidence-filtered import cycles excluding package barrels,
    /// and churn × coupling hotspots incorporating call fan-in and file size.
    ///
    /// Reuses [`devmap_analyze::graph_intel_with_options`] — the exact same
    /// scoring engine used by `code_graph.json` — so interactive rankings and
    /// static exports agree for the same generation.
    pub fn graph_intel(
        &self,
        token_budget: u32,
        kind: Option<GraphIntelKind>,
        under: Option<&str>,
    ) -> anyhow::Result<GraphIntelReport> {
        self.exit(|| {
            let Some((gen_id, repo_root, files)) = self.latest_scope_inputs()? else {
                let reason = "no persisted generation is available";
                let god_nodes = unavailable_response(ResolutionAvailability::Unavailable {
                    reason: reason.to_string(),
                });
                let circular_imports = unavailable_response(ResolutionAvailability::Unavailable {
                    reason: reason.to_string(),
                });
                let hotspots = unavailable_response(ResolutionAvailability::Unavailable {
                    reason: reason.to_string(),
                });
                let completeness = CompositeCompleteness::from_responses([
                    ResponseCompleteness::from(&god_nodes),
                    ResponseCompleteness::from(&circular_imports),
                    ResponseCompleteness::from(&hotspots),
                ]);
                return Ok(GraphIntelReport {
                    index_state: IndexState::Ready,
                    recovery_action: None,
                    completeness,
                    god_nodes,
                    circular_imports,
                    hotspots,
                    hotspots_computed: false,
                    hotspots_unavailable_reason: reason.to_string(),
                    hotspots_churn_truncated: false,
                });
            };
            self.cancel.check()?;

            let known_files: std::collections::BTreeSet<&str> =
                files.iter().map(|(path, _)| path.as_str()).collect();
            let scope = match under {
                None => None,
                Some(raw) => {
                    let scope = clone_path_scope(raw, repo_root.as_deref())
                        .map_err(|message| anyhow::Error::new(InvalidParameter { message }))?;
                    let indexed = known_files
                        .iter()
                        .any(|path| devmap_analyze::path_is_under(path, &scope));
                    if !indexed {
                        return Err(anyhow::Error::new(InvalidParameter {
                            message: format!(
                                "intel path {raw:?}: no indexed file is under {scope:?}, so a \
                                 report narrowed to it would be empty for want of a file, not for \
                                 want of findings; name a repository-relative file or directory \
                                 the index holds"
                            ),
                        }));
                    }
                    Some(scope)
                }
            };

            let want_gods = matches!(kind, None | Some(GraphIntelKind::GodNodes));
            let want_cycles = matches!(kind, None | Some(GraphIntelKind::CircularImports));
            let want_hotspots = matches!(kind, None | Some(GraphIntelKind::Hotspots));

            let churn = match kind {
                Some(GraphIntelKind::GodNodes) => devmap_analyze::FileChurn::unavailable(
                    "not requested (filtered to god_nodes)",
                ),
                Some(GraphIntelKind::CircularImports) => devmap_analyze::FileChurn::unavailable(
                    "not requested (filtered to circular_imports)",
                ),
                None | Some(GraphIntelKind::Hotspots) => match repo_root.as_deref() {
                    Some(root) => crate::inventory::churn(std::path::Path::new(root)),
                    None => devmap_analyze::FileChurn::unavailable(
                        "no repository root was recorded for this generation, so no history was read",
                    ),
                },
            };

            let view = self.view();
            if view.is_clean_persisted()
                && view
                    .persisted_store()
                    .precomputed_intel_meta(gen_id)?
                    .is_some()
            {
                let persisted = view.persisted_store();
                self.cancel.check()?;
                let (god_nodes, god_nodes_total) = if want_gods {
                    persisted.precomputed_god_nodes(
                        gen_id,
                        scope.as_deref(),
                        Some((token_budget as usize).max(1)),
                        true,
                    )?
                } else {
                    (Vec::new(), 0)
                };
                self.cancel.check()?;
                let circular_imports: Vec<_> = if want_cycles {
                    let (cycles, _) = persisted.precomputed_import_cycles(gen_id, None)?;
                    cycles
                        .into_iter()
                        .filter(|cycle| {
                            scope.as_deref().is_none_or(|s| {
                                cycle
                                    .nodes
                                    .iter()
                                    .any(|path| devmap_analyze::path_is_under(path, s))
                            })
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                self.cancel.check()?;
                let hotspots: Vec<_> = if want_hotspots && churn.computed {
                    let churn_paths: Vec<&str> = churn
                        .commits_by_path
                        .keys()
                        .map(String::as_str)
                        .filter(|path| {
                            !devmap_extract::languages::is_test_path(path)
                                && scope
                                    .as_deref()
                                    .is_none_or(|s| devmap_analyze::path_is_under(path, s))
                        })
                        .collect();
                    let coupling =
                        persisted.precomputed_file_coupling_for_paths(gen_id, &churn_paths)?;
                    let (scored, _) = devmap_analyze::score_hotspots_from_coupling(
                        &churn,
                        |path| coupling.get(path),
                        true,
                        usize::MAX,
                    );
                    scored
                } else {
                    Vec::new()
                };

                let (god_budget, cycle_budget, hotspot_budget) = match kind {
                    Some(GraphIntelKind::GodNodes) => (token_budget, 1, 1),
                    Some(GraphIntelKind::CircularImports) => (1, token_budget, 1),
                    Some(GraphIntelKind::Hotspots) => (1, 1, token_budget),
                    None => {
                        let active = usize::from(god_nodes_total > 0)
                            + usize::from(!circular_imports.is_empty())
                            + usize::from(!hotspots.is_empty());
                        if active <= 1 {
                            (token_budget, token_budget, token_budget)
                        } else {
                            let share = (token_budget / active as u32).max(1);
                            let remainder = token_budget.saturating_sub(share * active as u32);
                            let g = if god_nodes_total == 0 {
                                1
                            } else {
                                share.saturating_add(remainder)
                            };
                            let c = if circular_imports.is_empty() { 1 } else { share };
                            let h = if hotspots.is_empty() { 1 } else { share };
                            (g, c, h)
                        }
                    }
                };

                let analysis_status = persisted.latest_analysis_status()?;
                let corpus_gap = analysis_status_gap_from_status(analysis_status.as_ref());
                let churn_caveat = churn.truncated.then_some(
                    "git churn history window was truncated; hotspot churn counts and scores are a lower bound",
                );
                let mut god_nodes = budget_take_with_total(
                    god_nodes,
                    u32::try_from(god_nodes_total).unwrap_or(u32::MAX),
                    god_budget,
                    god_node_tokens,
                );
                let mut circular_imports =
                    budget_take(circular_imports, cycle_budget, import_cycle_tokens);
                let mut hotspots = budget_take(hotspots, hotspot_budget, hotspot_tokens);
                attach_composite_caveats(&mut god_nodes, corpus_gap.as_deref(), None);
                attach_composite_caveats(&mut circular_imports, corpus_gap.as_deref(), None);
                attach_composite_caveats(&mut hotspots, corpus_gap.as_deref(), churn_caveat);
                let completeness = CompositeCompleteness::from_responses([
                    ResponseCompleteness::from(&god_nodes),
                    ResponseCompleteness::from(&circular_imports),
                    ResponseCompleteness::from(&hotspots),
                ]);

                return Ok(GraphIntelReport {
                    index_state: IndexState::Ready,
                    recovery_action: None,
                    completeness,
                    god_nodes,
                    circular_imports,
                    hotspots,
                    hotspots_computed: churn.computed,
                    hotspots_unavailable_reason: churn.unavailable_reason,
                    hotspots_churn_truncated: churn.truncated,
                });
            }

            let mut edges = Vec::new();
            let corpus_gap = if let Some((_, index)) = self.generation_edges_with_id()? {
                for id in 0..index.len() as u32 {
                    if id & 4095 == 0 {
                        self.cancel.check()?;
                    }
                    // Matches `METRIC_FLOOR_MILLIS` (400) in `devmap_analyze::graph_intel`.
                    if !index.admits(id, 0.4) {
                        continue;
                    }
                    edges.push(resolved_edge_from_stored(index.stored_edge(id))?);
                }
                analysis_status_gap(index.analysis())
            } else {
                analysis_status_gap(None)
            };
            self.cancel.check()?;

            let (symbol_sizes, _) = self.view().latest_symbol_sizes()?;
            self.cancel.check()?;

            let intel = devmap_analyze::graph_intel_with_options(
                &edges,
                &churn,
                &known_files,
                &symbol_sizes,
                devmap_analyze::GraphIntelCaps::UNCAPPED,
            );

            let god_nodes: Vec<_> = if want_gods {
                intel
                    .god_nodes
                    .into_iter()
                    .filter(|node| {
                        scope
                            .as_deref()
                            .is_none_or(|s| devmap_analyze::path_is_under(&node.path, s))
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let circular_imports: Vec<_> = if want_cycles {
                intel
                    .circular_imports
                    .into_iter()
                    .filter(|cycle| {
                        scope.as_deref().is_none_or(|s| {
                            cycle
                                .nodes
                                .iter()
                                .any(|path| devmap_analyze::path_is_under(path, s))
                        })
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let hotspots: Vec<_> = if want_hotspots {
                intel
                    .hotspots
                    .into_iter()
                    .filter(|h| {
                        scope
                            .as_deref()
                            .is_none_or(|s| devmap_analyze::path_is_under(&h.path, s))
                    })
                    .collect()
            } else {
                Vec::new()
            };

            let (god_budget, cycle_budget, hotspot_budget) = match kind {
                Some(GraphIntelKind::GodNodes) => (token_budget, 1, 1),
                Some(GraphIntelKind::CircularImports) => (1, token_budget, 1),
                Some(GraphIntelKind::Hotspots) => (1, 1, token_budget),
                None => {
                    let active = usize::from(!god_nodes.is_empty())
                        + usize::from(!circular_imports.is_empty())
                        + usize::from(!hotspots.is_empty());
                    if active <= 1 {
                        (token_budget, token_budget, token_budget)
                    } else {
                        let share = (token_budget / active as u32).max(1);
                        let remainder = token_budget.saturating_sub(share * active as u32);
                        let g = if god_nodes.is_empty() {
                            1
                        } else {
                            share.saturating_add(remainder)
                        };
                        let c = if circular_imports.is_empty() { 1 } else { share };
                        let h = if hotspots.is_empty() { 1 } else { share };
                        (g, c, h)
                    }
                }
            };

            let mut god_nodes = budget_take(god_nodes, god_budget, god_node_tokens);
            let mut circular_imports =
                budget_take(circular_imports, cycle_budget, import_cycle_tokens);
            let mut hotspots = budget_take(hotspots, hotspot_budget, hotspot_tokens);
            let churn_caveat = intel.hotspots_churn_truncated.then_some(
                "git churn history window was truncated; hotspot churn counts and scores are a lower bound",
            );
            attach_composite_caveats(&mut god_nodes, corpus_gap.as_deref(), None);
            attach_composite_caveats(&mut circular_imports, corpus_gap.as_deref(), None);
            attach_composite_caveats(&mut hotspots, corpus_gap.as_deref(), churn_caveat);
            let completeness = CompositeCompleteness::from_responses([
                ResponseCompleteness::from(&god_nodes),
                ResponseCompleteness::from(&circular_imports),
                ResponseCompleteness::from(&hotspots),
            ]);

            Ok(GraphIntelReport {
                index_state: IndexState::Ready,
                recovery_action: None,
                completeness,
                god_nodes,
                circular_imports,
                hotspots,
                hotspots_computed: intel.hotspots_computed,
                hotspots_unavailable_reason: intel.hotspots_unavailable_reason,
                hotspots_churn_truncated: intel.hotspots_churn_truncated,
            })
        })
    }

    /// Unified, diff-scoped structural diagnostics over a single index
    /// generation.
    ///
    /// Combines dead symbols (with abandoned cycles and exclusion metadata),
    /// unwired candidates, duplicate bodies (`clones`), and graph intelligence
    /// (`god_nodes`, `hotspots`, `circular_imports`) in one versioned envelope.
    /// When `paths` is non-empty, findings are scoped to those repository-
    /// relative files or directory prefixes while preserving all cluster,
    /// exclusion, truncation, and incomplete-walk metadata.
    pub fn diagnostics(
        &self,
        token_budget: u32,
        paths: &[String],
        include_churn: bool,
    ) -> anyhow::Result<DiagnosticsReport> {
        self.diagnostics_with_options(
            token_budget,
            &DiagnosticsOptions {
                paths,
                include_churn,
                ..DiagnosticsOptions::default()
            },
        )
    }

    /// Unified diagnostics envelope with full SQL-filtered dead-symbol options,
    /// multi-path clone filtering, and `--since` / `--delta` baseline diffing.
    pub fn diagnostics_with_options(
        &self,
        token_budget: u32,
        options: &DiagnosticsOptions<'_>,
    ) -> anyhow::Result<DiagnosticsReport> {
        self.exit(|| {
            self.cancel.check()?;
            if options.delta && options.since.is_none() {
                return Err(anyhow::Error::new(InvalidParameter {
                    message: "--delta requires --since <REV> to select a base revision".to_string(),
                }));
            }
            let view = self.view();
            let freshness = view.source_freshness();
            let Some(gen_before) = view.latest_generation_id()? else {
                let reason = "no persisted generation is available".to_string();
                let dead = unavailable_response(ResolutionAvailability::Unavailable {
                    reason: reason.clone(),
                });
                let unwired = UnwiredReport {
                    incomplete_reason: Some(reason.clone()),
                    ..UnwiredReport::default()
                };
                let clones = CloneReport {
                    index_state: IndexState::Ready,
                    recovery_action: None,
                    groups: unavailable_response(ResolutionAvailability::Unavailable {
                        reason: reason.clone(),
                    }),
                    signed_symbols: 0,
                    unsigned_symbols: 0,
                    lsh_buckets_skipped: 0,
                    lsh_candidates_affected: 0,
                    lsh_incomplete: false,
                    delta_basis: None,
                };
                let graph_intel = DiagnosticsGraphIntel {
                    hotspots_computed: false,
                    hotspots_unavailable_reason: reason.clone(),
                    incomplete_reason: Some(reason),
                    ..DiagnosticsGraphIntel::default()
                };
                let completeness = diagnostics_completeness(
                    &dead,
                    &unwired,
                    &clones,
                    &graph_intel,
                    None,
                    freshness,
                );
                return Ok(DiagnosticsReport {
                    index_state: IndexState::Ready,
                    recovery_action: None,
                    completeness,
                    schema_version: DIAGNOSTICS_SCHEMA_VERSION,
                    generation_id: None,
                    resolution: ResolutionAvailability::Unavailable {
                        reason: "no persisted generation is available".to_string(),
                    },
                    scoped_paths: Vec::new(),
                    dead,
                    unwired,
                    clones,
                    graph_intel,
                    delta_basis: None,
                });
            };

            let repo_root = view.latest_repo_root()?;
            let scoped_paths = normalize_diagnostic_scopes(options.paths, repo_root.as_deref())?;
            let in_scope = |file_path: &str| -> bool {
                scoped_paths.is_empty()
                    || scoped_paths
                        .iter()
                        .any(|scope| devmap_analyze::path_is_under(file_path, scope))
            };
            let include_churn = options.include_churn;

            // Split token budget across dead symbols and clones so neither
            // starves the other.
            let dead_budget = (token_budget / 2).max(DEAD_SYMBOL_TOKENS);
            let clone_budget = token_budget.saturating_sub(dead_budget).max(128);

            // 1. Dead symbols + abandoned clusters + excluded population via
            // SQL filtering (eliminating the legacy 512..8192 in-memory cap).
            self.cancel.check()?;
            let name_filter = crate::scope::NameQueryFilter::new(
                &scoped_paths,
                options.languages,
                options.kinds,
            )?;
            let mut dead = self.dead_symbols_with_options(
                dead_budget,
                &DeadQueryOptions {
                    filter: name_filter.as_ref(),
                    min_confidence: options.min_confidence,
                    since: options.since,
                    delta: options.delta,
                },
            )?;
            dead.source_freshness = freshness.clone();
            if let Some(ref mut clusters) = dead.dead_clusters {
                if !scoped_paths.is_empty() {
                    clusters.retain(|cluster| {
                        cluster.members.iter().any(|member| {
                            let file = member.split("::").next().unwrap_or(member);
                            in_scope(file)
                        })
                    });
                }
            }
            let delta_basis = dead.delta_basis.clone();

            // 2. Clones (multi-path + optional baseline delta, keeping every
            // member of matching groups so duplicate locations remain visible).
            self.cancel.check()?;
            let mut clones = self.clones_with_options(
                clone_budget,
                &CloneQueryOptions {
                    kind: options.clone_kind,
                    min_nodes: options.min_nodes,
                    under: None,
                    paths: &scoped_paths,
                    include_tests: options.include_tests,
                    cross_file_only: options.cross_file_only,
                    min_similarity: options.min_similarity,
                    min_confidence: 0.0,
                    granularity: options.granularity,
                    since: options.since,
                    delta: options.delta,
                },
            )?;
            clones.groups.source_freshness = freshness.clone();

            // 3. Unwired candidates and graph_intel: use precomputed v44
            // SQLite summary tables + persisted `generations.analysis_json`
            // `$.unwired` on clean stores, falling back transparently on
            // pre-v44 stores, out-of-band `edge_rows` anomalies, or dirty
            // stacked worktrees.
            self.cancel.check()?;
            let churn = if !include_churn {
                devmap_analyze::FileChurn::unavailable("churn skipped by caller (--no-churn)")
            } else {
                match repo_root.as_deref() {
                    Some(root) => crate::inventory::churn(Path::new(root)),
                    None => devmap_analyze::FileChurn::unavailable(
                        "no repo root recorded for this generation",
                    ),
                }
            };

            let precomputed_unwired_and_meta = if view.is_clean_persisted() {
                let persisted = view.persisted_store();
                match (
                    persisted.unwired_for_generation(gen_before)?,
                    persisted.precomputed_intel_meta(gen_before)?,
                ) {
                    (Some(unwired_scan), Some(_meta)) => Some(unwired_scan),
                    _ => None,
                }
            } else {
                None
            };

            let (mut unwired, mut graph_intel) = if let Some(unwired_scan) =
                precomputed_unwired_and_meta
            {
                let persisted = view.persisted_store();
                let unwired = build_unwired_report(
                    unwired_scan,
                    in_scope,
                    crate::manifest::UNWIRED_CANDIDATE_CAP,
                );

                self.cancel.check()?;
                let (top_gods, god_nodes_total) = persisted.precomputed_god_nodes(
                    gen_before,
                    None,
                    Some(devmap_analyze::GOD_NODE_CAP),
                    false,
                )?;
                let god_nodes_truncated = god_nodes_total > top_gods.len();

                self.cancel.check()?;
                let (top_cycles, circular_imports_total) = persisted.precomputed_import_cycles(
                    gen_before,
                    Some(devmap_analyze::IMPORT_CYCLE_CAP),
                )?;
                let circular_imports_truncated = circular_imports_total > top_cycles.len();

                self.cancel.check()?;
                let (top_hotspots, hotspots_total) = if churn.computed {
                    let churn_paths: Vec<&str> = churn
                        .commits_by_path
                        .keys()
                        .map(String::as_str)
                        .filter(|path| !devmap_extract::languages::is_test_path(path))
                        .collect();
                    let coupling =
                        persisted.precomputed_file_coupling_for_paths(gen_before, &churn_paths)?;
                    devmap_analyze::score_hotspots_from_coupling(
                        &churn,
                        |path| coupling.get(path),
                        false,
                        devmap_analyze::HOTSPOT_CAP,
                    )
                } else {
                    (Vec::new(), 0)
                };
                let hotspots_truncated = hotspots_total > top_hotspots.len();

                let graph_intel = DiagnosticsGraphIntel {
                    god_nodes: top_gods
                        .into_iter()
                        .filter(|node| in_scope(&node.path))
                        .collect(),
                    god_nodes_total,
                    god_nodes_truncated,
                    circular_imports: top_cycles
                        .into_iter()
                        .filter(|cycle| {
                            scoped_paths.is_empty() || cycle.nodes.iter().any(|node| in_scope(node))
                        })
                        .collect(),
                    circular_imports_total,
                    circular_imports_truncated,
                    hotspots: top_hotspots
                        .into_iter()
                        .filter(|spot| in_scope(&spot.path))
                        .collect(),
                    hotspots_total,
                    hotspots_truncated,
                    hotspots_computed: churn.computed,
                    hotspots_unavailable_reason: churn.unavailable_reason,
                    hotspots_churn_truncated: churn.truncated,
                    incomplete_reason: None,
                };
                (unwired, graph_intel)
            } else {
                self.cancel.check()?;
                let extractions = view.latest_extractions_cancellable(&self.cancel)?;
                self.cancel.check()?;
                let mut edges = Vec::new();
                if let Some((_, index)) = view.generation_edges_with_id(&self.cancel)? {
                    edges.reserve(index.len());
                    for id in 0..index.len() as u32 {
                        self.cancel.check_every(id as usize + 1)?;
                        if !index.admits(id, 0.0) {
                            continue;
                        }
                        edges.push(resolved_edge_from_stored(index.stored_edge(id))?);
                    }
                }
                self.cancel.check()?;

                let unwired_scan = devmap_analyze::unwired_candidates(&extractions, &edges);
                let unwired = build_unwired_report(
                    unwired_scan,
                    in_scope,
                    crate::manifest::UNWIRED_CANDIDATE_CAP,
                );

                let known_files: std::collections::BTreeSet<&str> = extractions
                    .iter()
                    .map(|ext| ext.file_path.as_str())
                    .collect();
                let intel = devmap_analyze::graph_intel(&edges, &churn, &known_files);
                let god_nodes_truncated = intel.god_nodes_truncated();
                let circular_imports_truncated = intel.circular_imports_truncated();
                let hotspots_truncated = intel.hotspots_truncated();
                let graph_intel = DiagnosticsGraphIntel {
                    god_nodes: intel
                        .god_nodes
                        .into_iter()
                        .filter(|node| in_scope(&node.path))
                        .collect(),
                    god_nodes_total: intel.god_nodes_total,
                    god_nodes_truncated,
                    circular_imports: intel
                        .circular_imports
                        .into_iter()
                        .filter(|cycle| {
                            scoped_paths.is_empty() || cycle.nodes.iter().any(|node| in_scope(node))
                        })
                        .collect(),
                    circular_imports_total: intel.circular_imports_total,
                    circular_imports_truncated,
                    hotspots: intel
                        .hotspots
                        .into_iter()
                        .filter(|spot| in_scope(&spot.path))
                        .collect(),
                    hotspots_total: intel.hotspots_total,
                    hotspots_truncated,
                    hotspots_computed: intel.hotspots_computed,
                    hotspots_unavailable_reason: intel.hotspots_unavailable_reason,
                    hotspots_churn_truncated: intel.hotspots_churn_truncated,
                    incomplete_reason: None,
                };
                (unwired, graph_intel)
            };

            // Verify single-generation consistency: if the store advanced while
            // we were reading, mark the sections incomplete rather than
            // presenting a torn snapshot as clean.
            let gen_after = view.latest_generation_id()?;
            if gen_after != Some(gen_before) {
                let torn = format!(
                    "index generation changed during diagnostics read (started at {gen_before}, ended at {gen_after:?})"
                );
                dead.walk_incomplete =
                    devmap_analyze::combine_reasons(dead.walk_incomplete.take(), Some(torn.clone()));
                unwired.incomplete_reason = Some(torn.clone());
                graph_intel.incomplete_reason = Some(torn);
            }

            let completeness = diagnostics_completeness(
                &dead,
                &unwired,
                &clones,
                &graph_intel,
                delta_basis.as_ref(),
                freshness,
            );
            Ok(DiagnosticsReport {
                index_state: IndexState::Ready,
                recovery_action: None,
                completeness,
                schema_version: DIAGNOSTICS_SCHEMA_VERSION,
                generation_id: Some(gen_before),
                resolution: ResolutionAvailability::Available,
                scoped_paths,
                dead,
                unwired,
                clones,
                graph_intel,
                delta_basis,
            })
        })
    }

    /// Definitions in one file as signature plus span — never the body.
    ///
    /// An empty file and a path the index does not contain are different
    /// envelopes ([`SkeletonPresence`]). When `signature` is absent the span
    /// is still returned and `signature_note` says so explicitly.
    pub fn skeleton(&self, path: &str, token_budget: u32) -> anyhow::Result<SkeletonReport> {
        self.exit(|| {
            self.cancel.check()?;
            let source_root = self.latest_repo_root()?;
            let path = resolve_skeleton_path(source_root.as_deref(), path);
            let freshness = if let Some(stacked) = self.stacked.filter(|s| s.has_delta_changes()) {
                stacked.delta_source_freshness()
            } else {
                SourceFreshness::from_store(self.store.query_source_freshness())
            };
            // Pre-query readiness gate: short-circuit before any path lookup
            // when no generation has been built yet.
            let Some(gen_id) = self.require_built_generation()? else {
                return Ok(SkeletonReport {
                    index_state: IndexState::Unbuilt,
                    recovery_action: Some(self.index_recovery_action()),
                    file: path,
                    presence: SkeletonPresence::NotInIndex,
                    items: Vec::new(),
                    shown: 0,
                    hidden: 0,
                    total: 0,
                    truncated: false,
                    walk_incomplete: None,
                    source_freshness: freshness,
                    resolution: ResolutionAvailability::Unavailable {
                        reason: "no persisted generation is available".to_string(),
                    },
                    recovery: None,
                });
            };
            let Some(extraction) = self.latest_extraction_for_path(&path)? else {
                // A built index that does not hold this path: name the closest
                // indexed paths so a typo is recoverable.
                let suggestions = match self.latest_scope_inputs()? {
                    Some((scope_gen_id, _, files)) if scope_gen_id == gen_id => {
                        let paths: Vec<String> =
                            files.into_iter().map(|(file_path, _)| file_path).collect();
                        crate::recovery::suggest_paths(&paths, &path, &self.cancel)?
                    }
                    _ => Vec::new(),
                };
                let recovery = Some(crate::recovery::file_not_in_index_hint(&path, suggestions));
                return Ok(SkeletonReport {
                    index_state: IndexState::Ready,
                    recovery_action: None,
                    file: path,
                    presence: SkeletonPresence::NotInIndex,
                    items: Vec::new(),
                    shown: 0,
                    hidden: 0,
                    total: 0,
                    truncated: false,
                    walk_incomplete: None,
                    source_freshness: freshness,
                    resolution: ResolutionAvailability::Available,
                    recovery,
                });
            };

            let walk_incomplete = skeleton_walk_incomplete(&extraction);

            if extraction.symbols.is_empty() {
                return Ok(SkeletonReport {
                    index_state: IndexState::Ready,
                    recovery_action: None,
                    file: path,
                    presence: SkeletonPresence::Empty,
                    items: Vec::new(),
                    shown: 0,
                    hidden: 0,
                    total: 0,
                    truncated: false,
                    walk_incomplete,
                    source_freshness: freshness,
                    resolution: ResolutionAvailability::Available,
                    recovery: None,
                });
            }

            // Prefer the on-disk file for line conversion so the numbers match what
            // an editor shows. Spans were recorded against the indexed content; a
            // dirty buffer can shift them, which is disclosed via lines_from_bytes
            // only when the file cannot be read at all.
            let on_disk = devmap_extract::safe_fs::read_repo_source(
                source_root.as_deref().map(Path::new),
                &path,
                devmap_extract::MAX_SOURCE_BYTES,
            )
            .ok();
            let line_index = on_disk.as_deref().map(LineIndex::new);
            // A secret file's declarations are its own text, so a skeleton of one
            // gives the spans and withholds the signatures.
            let withheld = devmap_extract::secret::is_secret_path(&path)
                .then(|| devmap_extract::secret::WITHHELD_SECRET_PATH.to_string());

            let mut items: Vec<SkeletonSymbol> = extraction
                .symbols
                .iter()
                .map(|sym| {
                    skeleton_symbol(&path, sym.into(), withheld.as_deref(), line_index.as_ref())
                })
                .collect();
            // Stable order: declaration order in the file (by start byte), then name.
            items.sort_by(|a, b| {
                a.start_byte
                    .cmp(&b.start_byte)
                    .then(a.qualified_name.cmp(&b.qualified_name))
            });

            let total = u32::try_from(items.len()).unwrap_or(u32::MAX);
            let mut packed = budget_take(items, token_budget, skeleton_symbol_tokens);
            packed.total = total;
            packed.hidden = total.saturating_sub(packed.shown);
            packed.truncated = packed.hidden > 0;

            Ok(SkeletonReport {
                index_state: IndexState::Ready,
                recovery_action: None,
                file: path,
                presence: SkeletonPresence::Indexed,
                items: packed.items,
                shown: packed.shown,
                hidden: packed.hidden,
                total: packed.total,
                truncated: packed.truncated,
                walk_incomplete,
                source_freshness: freshness,
                resolution: ResolutionAvailability::Available,
                recovery: None,
            })
        })
    }

    /// Whole-repository token-budgeted PageRank symbol map.
    ///
    /// Ranks symbols across the repository via [`crate::ask::personalized_pagerank`]
    /// (optionally boosted by `query.focus_paths`) and formats signatures using
    /// [`Self::skeleton`]-style metadata strictly fitted to `query.budget`.
    pub fn repo_map(
        &self,
        query: &crate::repo_map::RepoMapQuery,
    ) -> anyhow::Result<crate::repo_map::RepoMapReport> {
        self.exit(|| {
            self.cancel.check()?;
            let source_root = self.latest_repo_root()?;
            let freshness = if let Some(stacked) = self.stacked.filter(|s| s.has_delta_changes()) {
                stacked.delta_source_freshness()
            } else {
                SourceFreshness::from_store(self.store.query_source_freshness())
            };
            let budget = query.budget.min(MAX_TOKEN_BUDGET);
            let unbuilt = || {
                crate::repo_map::RepoMapReport::unbuilt(
                    budget,
                    freshness.clone(),
                    self.index_recovery_action(),
                )
            };
            if self.require_built_generation()?.is_none() {
                return Ok(unbuilt());
            }
            let Some((_, scope_root, files)) = self.latest_scope_inputs()? else {
                return Ok(unbuilt());
            };
            // Focus prefixes and the language filter are validated by the one
            // scope owner: a prefix or language the index lacks is refused,
            // never answered as an empty (or unboosted) map.
            let focus = match crate::scope::SymbolScope::new(&query.focus_paths, &[])? {
                Some(scope) => scope.resolve(&files, scope_root.as_deref())?.report.paths,
                None => Vec::new(),
            };
            let language_scope = match crate::scope::SymbolScope::new(&[], &query.languages)? {
                Some(scope) => Some(scope.resolve(&files, scope_root.as_deref())?),
                None => None,
            };
            let files: Vec<crate::repo_map::RepoMapFile> = self
                .store
                .latest_extractions_as_until(&mut || self.cancel.check().is_err())?
                .ok_or_else(|| anyhow::Error::new(crate::cancel::QueryCancelled))?;
            let edges = self.generation_edges()?;
            crate::repo_map::build_repo_map(
                &files,
                edges.as_deref(),
                source_root.as_deref(),
                query,
                focus,
                language_scope.as_ref(),
                freshness,
                &self.cancel,
            )
        })
    }

    /// Rank symbols by TF-IDF similarity of their names to `query`.
    ///
    /// Complements `search`, which is FTS5 prefix matching: that finds symbols
    /// whose names *contain* the query, this finds symbols whose names are
    /// *about* it. `LLMCache` for "llm cache", `compute_freshness` for
    /// "freshness computation".
    ///
    /// Scores nothing when no symbol shares a term with the query, rather than
    /// returning the whole corpus ordered by a zero. "Nothing matched" is an
    /// answer.
    pub fn search_semantic(
        &self,
        query: &str,
        token_budget: u32,
    ) -> anyhow::Result<Response<SymbolHit>> {
        self.search_semantic_scoped(query, token_budget, None)
    }

    /// [`Self::search_semantic`] over the symbols `scope` admits, with IDF
    /// computed over that corpus alone. `None` is the whole repository. A
    /// scope that names no indexed file is refused; see [`crate::scope`].
    pub fn search_semantic_scoped(
        &self,
        query: &str,
        token_budget: u32,
        scope: Option<&crate::scope::SymbolScope>,
    ) -> anyhow::Result<Response<SymbolHit>> {
        self.search_semantic_filtered(query, token_budget, scope, &[])
    }

    /// [`Self::search_semantic_scoped`] further restricted to `kinds`.
    ///
    /// Kinds are retained before scoring, so `total` counts only matches of
    /// those kinds. A kind that labels nothing in the already path- and
    /// language-scoped rows is refused. Kind-only, with no [`SymbolScope`],
    /// still sets `scope`.
    pub fn search_semantic_filtered(
        &self,
        query: &str,
        token_budget: u32,
        scope: Option<&crate::scope::SymbolScope>,
        kinds: &[String],
    ) -> anyhow::Result<Response<SymbolHit>> {
        self.exit(|| {
            self.cancel.check()?;
            let wt_root = self
                .stacked
                .map(|s| s.worktree_root().to_string_lossy().into_owned());

            let resolved = if let Some(symbol_scope) = scope {
                let files_opt =
                    if let Some(stacked) = self.stacked.filter(|s| s.has_delta_changes()) {
                        stacked.latest_merged_files()?
                    } else {
                        self.store.latest_generation_files()?
                    };
                let Some((_, base_root, files)) = files_opt else {
                    return Ok(unavailable_response(ResolutionAvailability::Unavailable {
                        reason: "no persisted generation is available".to_string(),
                    }));
                };
                let root = wt_root.as_deref().or(base_root.as_deref());
                Some(symbol_scope.resolve(&files, root)?)
            } else {
                None
            };

            let allowed_paths = resolved.as_ref().map(|r| r.files());
            let kind_set: Option<std::collections::HashSet<String>> =
                (!kinds.is_empty()).then(|| kinds.iter().cloned().collect());
            let mut report = resolved.as_ref().map(|r| r.report.clone());

            if let Some(ref allowed_kinds) = kind_set {
                let stats_opt =
                    if let Some(stacked) = self.stacked.filter(|s| s.has_delta_changes()) {
                        stacked.generation_kind_stats(allowed_paths, Some(allowed_kinds))?
                    } else {
                        self.store
                            .generation_kind_stats(allowed_paths, Some(allowed_kinds))?
                    };
                let Some(stats) = stats_opt else {
                    return Ok(unavailable_response(ResolutionAvailability::Unavailable {
                        reason: "no persisted generation is available".to_string(),
                    }));
                };
                let missing: Vec<String> = kinds
                    .iter()
                    .filter(|kind| !stats.present_kinds.contains(kind.as_str()))
                    .cloned()
                    .collect();
                if !missing.is_empty() {
                    anyhow::bail!(crate::scope::missing_kind_message(
                        &missing,
                        &stats.present_kinds,
                        scope.is_some()
                    ));
                }
                let mut built = report.unwrap_or_else(|| crate::scope::ScopeReport {
                    paths: Vec::new(),
                    languages: Vec::new(),
                    kinds: Vec::new(),
                    files: 0,
                    symbols: 0,
                    corpus_files: 0,
                    corpus_symbols: 0,
                    related_tests_outside_scope: 0,
                });
                built.kinds = kinds.to_vec();
                built.symbols = stats.scoped_symbols;
                if scope.is_none() {
                    built.files = stats.scoped_kind_files;
                    built.corpus_files = match stats.analysis.as_ref() {
                        Some(disclosure) if disclosure.total_files > 0 => {
                            u32::try_from(disclosure.total_files).unwrap_or(u32::MAX)
                        }
                        _ => stats.total_symbol_files,
                    };
                    built.corpus_symbols = match stats.analysis.as_ref() {
                        Some(disclosure) if disclosure.total_symbols > 0 => {
                            u32::try_from(disclosure.total_symbols).unwrap_or(u32::MAX)
                        }
                        _ => stats.total_symbols,
                    };
                } else {
                    built.corpus_symbols = match stats.analysis.as_ref() {
                        Some(disclosure) if disclosure.total_symbols > 0 => {
                            u32::try_from(disclosure.total_symbols).unwrap_or(u32::MAX)
                        }
                        _ => stats.total_symbols,
                    };
                    if let Some(disclosure) = stats.analysis.as_ref() {
                        if disclosure.total_files > 0 {
                            built.corpus_files =
                                u32::try_from(disclosure.total_files).unwrap_or(u32::MAX);
                        }
                    }
                }
                report = Some(built);
            }

            let query_terms = crate::semantic::tokenize(query);
            let probe_terms = crate::semantic::coverage_note_terms(query);
            let candidate_limit = search_page_size(token_budget).max(crate::ask::ASK_COVERAGE_HEAD);
            let opts = devmap_store::AskFtsOptions {
                allowed_paths,
                allowed_kinds: kind_set.as_ref(),
                names_only: true,
                need_bm25_stats: false,
            };

            let page_opt = if let Some(stacked) = self.stacked.filter(|s| s.has_delta_changes()) {
                stacked.ask_fts_candidates(&query_terms, &probe_terms, candidate_limit, opts)?
            } else {
                let mut page = self.store.ask_fts_candidates(
                    &query_terms,
                    &probe_terms,
                    candidate_limit,
                    opts,
                )?;
                if let (Some(ref mut p), Some(root)) = (&mut page, wt_root) {
                    p.repo_root = Some(root);
                }
                page
            };

            let Some(page) = page_opt else {
                return Ok(unavailable_response(ResolutionAvailability::Unavailable {
                    reason: "no persisted generation is available".to_string(),
                }));
            };

            if kinds.is_empty() {
                if let Some(ref mut r) = report {
                    r.symbols = page.scoped_symbols;
                    r.corpus_symbols = page.corpus_symbols;
                }
            }

            let mut response =
                self.search_semantic_over(query, token_budget, page, &probe_terms)?;
            response.scope = report;
            Ok(response)
        })
    }

    /// Sites where a string value is written.
    ///
    /// `exact` is equality. Otherwise the value contains `query` anywhere,
    /// case-sensitively, so `sky-time` matches `--sky-time` and `session.`
    /// matches `session.spawn`. A Rust module-level const's value
    /// is also reported at each use of that const. `shown + hidden == total`.
    /// `walk_incomplete` is set when no generation exists, or when the page
    /// cap cut the read before the budget did.
    pub fn literals(
        &self,
        query: &str,
        exact: bool,
        token_budget: u32,
    ) -> anyhow::Result<LiteralReport> {
        if query.trim().is_empty() {
            anyhow::bail!("literals requires a non-empty query");
        }
        self.exit(|| {
            if self.require_built_generation()?.is_none() {
                return Ok(LiteralReport {
                    index_state: IndexState::Unbuilt,
                    recovery_action: Some(self.index_recovery_action()),
                    query: query.to_string(),
                    exact,
                    items: Vec::new(),
                    shown: 0,
                    hidden: 0,
                    total: 0,
                    truncated: false,
                    tokens_used: 0,
                    walk_incomplete: Some("no persisted generation is available".to_string()),
                    recovery: None,
                });
            }
            let page = if let Some(stacked) = self.stacked {
                stacked.search_literals(query, exact, LITERAL_PAGE_CAP)?
            } else {
                self.store.search_literals(query, exact, LITERAL_PAGE_CAP)?
            };
            let Some(page) = page else {
                return Ok(LiteralReport {
                    index_state: IndexState::Unbuilt,
                    recovery_action: Some(self.index_recovery_action()),
                    query: query.to_string(),
                    exact,
                    items: Vec::new(),
                    shown: 0,
                    hidden: 0,
                    total: 0,
                    truncated: false,
                    tokens_used: 0,
                    walk_incomplete: Some("no persisted generation is available".to_string()),
                    recovery: None,
                });
            };
            let fetched = page.rows.len();
            let mut items = Vec::new();
            let mut tokens_used = 0u32;
            for row in page.rows {
                // The extractor stores what `literal_value_for` keeps; asked again
                // here because a store written before that rule still holds the
                // values until it is rebuilt.
                let withheld = devmap_extract::secret::is_secret_path(&row.file_path)
                    .then(|| devmap_extract::secret::WITHHELD_SECRET_PATH.to_string());
                let value =
                    devmap_extract::secret::literal_value_for(&row.file_path, &row.value)
                        .into_owned();
                let site = LiteralSite {
                    file_path: row.file_path,
                    line: row.line,
                    value,
                    qualified_name: row.qualified_name,
                    symbol_name: row.symbol_name,
                    withheld,
                };
                let cost = literal_site_tokens(&site);
                if cost > token_budget.saturating_sub(tokens_used) {
                    break;
                }
                tokens_used += cost;
                items.push(site);
            }
            let shown = u32::try_from(items.len()).unwrap_or(u32::MAX);
            let total = page.total;
            let hidden = total.saturating_sub(shown);
            let walk_incomplete =
                (shown == u32::try_from(fetched).unwrap_or(u32::MAX) && total > shown).then(|| {
                    format!(
                        "literal page cap of {LITERAL_PAGE_CAP} cut the read; {total} sites match and {fetched} were loaded"
                    )
                });
            Ok(LiteralReport {
                index_state: IndexState::Ready,
                recovery_action: None,
                query: query.to_string(),
                exact,
                items,
                shown,
                hidden,
                total,
                truncated: hidden > 0,
                tokens_used,
                walk_incomplete,
                recovery: (total == 0).then(|| crate::recovery::literals_empty_hint(query, exact)),
            })
        })
    }

    /// Markdown references that name code which no longer exists or has
    /// moved. `paths` and `exclude` are repo-relative prefixes; no `paths`
    /// means every indexed Markdown file. See [`crate::doc_drift`] for what is
    /// checked and what is deliberately skipped. `walk_incomplete` is set
    /// whenever anything was not checked for a reason other than those skips,
    /// and `available` is false (never an empty clean list) when no generation
    /// is persisted.
    pub fn doc_drift(
        &self,
        paths: &[String],
        exclude: &[String],
        token_budget: u32,
        default_excludes: bool,
    ) -> anyhow::Result<crate::doc_drift::DocDriftReport> {
        crate::doc_drift::doc_drift_report_with_stacked(
            self.store,
            self.stacked,
            &self.cancel,
            &crate::doc_drift::DocDriftOptions {
                paths,
                exclude,
                token_budget,
                default_excludes,
                limits: crate::doc_drift::Limits::default(),
            },
        )
    }

    /// Subsystem-level cycle detection, declarative boundary rule checking, and
    /// optional generation-over-generation structural diffing.
    pub fn arch_check(
        &self,
        opts: &crate::arch_check::ArchCheckOptions,
    ) -> anyhow::Result<crate::arch_check::ArchCheckReport> {
        self.exit(|| crate::arch_check::arch_check_report_on_view(self.view(), &self.cancel, opts))
    }

    fn search_semantic_over(
        &self,
        query: &str,
        token_budget: u32,
        page: devmap_store::AskFtsPage,
        probe_terms: &[String],
    ) -> anyhow::Result<Response<SymbolHit>> {
        let coverage_gap = search_coverage_gap(analysis_status_gap(page.analysis.as_ref()));
        if page.scoped_symbols == 0 || query.trim().is_empty() {
            let mut response = budget_take(Vec::new(), token_budget, |_| 0);
            if let Some(gap) = coverage_gap {
                response.add_honesty_caveat(crate::honesty::HonestyCaveat::CoverageGap {
                    category: crate::honesty::HonestyCategory::CoverageGap,
                    count: None,
                    message: gap,
                });
            }
            let note = empty_single_term_semantic_note(response.total, query);
            attach_component_note(&mut response, note);
            if !query.trim().is_empty() {
                response.recovery = Some(crate::recovery::semantic_empty_hint(query.trim()));
            }
            return Ok(response);
        }

        self.cancel.check()?;
        let total = page.total_matches;
        let repo_root = page.repo_root;

        // Compute `coverage_note` from FTS5 term-presence probes (`page.present_terms`)
        // and the pre-tokenized `name` and `qualified_name` columns of the top
        // `ASK_COVERAGE_HEAD` candidates (names-only, excluding docstrings).
        let coverage_note = if page.candidates.is_empty() || probe_terms.is_empty() {
            None
        } else {
            let (present, absent): (Vec<&String>, Vec<&String>) = probe_terms
                .iter()
                .partition(|term| page.present_terms.contains(term.as_str()));
            let head_len = page.candidates.len().min(crate::ask::ASK_COVERAGE_HEAD);
            let best = page
                .candidates
                .iter()
                .take(head_len)
                .map(|cand| {
                    let mut doc_terms: std::collections::HashSet<&str> =
                        std::collections::HashSet::new();
                    for col in [&cand.name_tokens, &cand.qualified_name_tokens] {
                        for tok in col.split_whitespace() {
                            doc_terms.insert(tok);
                        }
                    }
                    present
                        .iter()
                        .filter(|term| doc_terms.contains(term.as_str()))
                        .count()
                })
                .max()
                .unwrap_or(0);
            crate::semantic::coverage_note_from_parts(
                probe_terms,
                &present,
                &absent,
                best,
                head_len,
            )
        };

        // Materialise only as far down the ranking as the budget could reach.
        let mut hits = Vec::new();
        for cand in page
            .candidates
            .into_iter()
            .take(search_page_size(token_budget))
        {
            self.cancel.check()?;
            hits.push(hit_from_stored(
                cand.symbol,
                repo_root.as_deref(),
                token_budget,
                cand.score,
            ));
        }
        // `total` is the whole ranked match count, not the page: budgeting a page
        // and reporting its length as the total is how a capped sample comes
        // back labelled complete.
        let mut response = budget_take(hits, token_budget, search_hit_tokens);
        response.total = total;
        response.hidden = total.saturating_sub(response.shown);
        response.truncated = response.hidden > 0;
        // The same disclosure the keyword surface makes, for the same reason.
        // This function's own doc says "'Nothing matched' is an answer" — it
        // is, and it is also an answer whose scope the caller cannot see, since
        // the texts scored here are `name` and `qualified_name` and nothing
        // else. See [`SEARCH_SCOPE_NOTE`].
        if let Some(gap) = coverage_gap {
            response.add_honesty_caveat(crate::honesty::HonestyCaveat::coverage_gap(
                crate::honesty::HonestyCategory::CoverageGap,
                None,
                gap,
            ));
        }
        if let Some(gap) = empty_semantic_gap(response.total, query) {
            response.add_honesty_caveat(crate::honesty::HonestyCaveat::coverage_gap(
                crate::honesty::HonestyCategory::SearchScope,
                None,
                gap,
            ));
        }
        if let Some(note) = coverage_note {
            response.add_honesty_caveat(crate::honesty::HonestyCaveat::coverage_gap(
                crate::honesty::HonestyCategory::SearchScope,
                None,
                note,
            ));
        }
        let note = empty_single_term_semantic_note(response.total, query);
        attach_component_note(&mut response, note);
        if response.total == 0 && !query.trim().is_empty() {
            response.recovery = Some(crate::recovery::semantic_empty_hint(query.trim()));
        }
        Ok(response)
    }

    /// Plain-language find: name+docstring TF-IDF seeds, re-ranked by
    /// personalized PageRank over stored call edges.
    ///
    /// Distinct from [`Self::search_semantic`], which ranks names only and
    /// never walks the graph. Default `min_confidence` is the deterministic
    /// rung ([`crate::ASK_DEFAULT_MIN_CONFIDENCE`]); edges below it are
    /// excluded unless the caller lowers the floor. A seed set whose only
    /// call edges sit below that floor returns empty with an explicit
    /// withheld line — matches were not absent.
    pub fn ask(
        &self,
        query: &str,
        token_budget: u32,
        min_confidence: f32,
    ) -> anyhow::Result<Response<SymbolHit>> {
        self.ask_scoped(query, token_budget, min_confidence, None)
    }

    /// [`Self::ask`] over the symbols `scope` admits: seeds are scored with
    /// IDF over the scoped corpus, and PageRank walks only call edges whose
    /// two ends are both in scope. `None` is the whole repository. A scope
    /// that names no indexed file is refused; see [`crate::scope`].
    pub fn ask_scoped(
        &self,
        query: &str,
        token_budget: u32,
        min_confidence: f32,
        scope: Option<&crate::scope::SymbolScope>,
    ) -> anyhow::Result<Response<SymbolHit>> {
        self.exit(|| {
            Ok(self
                .ask_ranked(
                    query,
                    token_budget,
                    min_confidence,
                    crate::ask::AskShape::Hits,
                    scope,
                    &TestSymbols::new(),
                )?
                .0)
        })
    }

    /// [`Self::ask`], answered as an evidence pack: hits grouped by file in
    /// rank order — implementation hits ahead of test hits, unlike plain `ask`
    /// ([`crate::ask::AskShape`]) — each file marked test or implementation, the call edges
    /// that connect the hits, a nested hit's source folded into the hit that
    /// already shows it, and the test files that reach the implementation
    /// hits. See [`crate::evidence`].
    ///
    /// The budget is split: a [`EVIDENCE_TEST_BUDGET_SHARE`]th of it is held
    /// for the related-test list and the rest goes to the hits, so the pack as
    /// a whole never exceeds `token_budget`.
    pub fn ask_evidence(
        &self,
        query: &str,
        token_budget: u32,
        min_confidence: f32,
    ) -> anyhow::Result<crate::evidence::EvidencePack> {
        self.ask_evidence_scoped(query, token_budget, min_confidence, None)
    }

    /// [`Self::ask_evidence`] within `scope`, ranked as [`Self::ask_scoped`]
    /// ranks. `related_tests` lists only test files in scope; the pack's
    /// `scope.related_tests_outside_scope` counts the ones the walk reached
    /// and left out.
    pub fn ask_evidence_scoped(
        &self,
        query: &str,
        token_budget: u32,
        min_confidence: f32,
        scope: Option<&crate::scope::SymbolScope>,
    ) -> anyhow::Result<crate::evidence::EvidencePack> {
        self.exit(|| {
            let test_budget = token_budget / EVIDENCE_TEST_BUDGET_SHARE;
            let test_cell = TestSymbols::new();
            let (response, qualified, ranked_files, resolved) = self.ask_ranked(
                query,
                token_budget - test_budget,
                min_confidence,
                crate::ask::AskShape::Evidence,
                scope,
                &test_cell,
            )?;
            let no_tests = std::collections::HashSet::new();
            let (edges, test_symbols) = if response.items.is_empty() {
                (None, &no_tests)
            } else {
                (
                    self.generation_edges()?,
                    self.test_symbols_once(&test_cell)?,
                )
            };
            let (related_tests, coverage_gap, outside_scope) = match edges.as_deref() {
                Some(edges) => self.evidence_related_tests(
                    edges,
                    &response,
                    &qualified,
                    test_symbols,
                    test_budget,
                    min_confidence,
                    resolved.as_ref(),
                )?,
                None => (budget_take(Vec::new(), test_budget, |_| 0), None, 0),
            };
            // The pack states both directions of every hit — `calls` and
            // `called_by` — so its gap does too: the walk above asked about the
            // callers it could not follow, and this asks about the calls inside the
            // hits themselves.
            let callee_gap = match edges.as_deref() {
                Some(edges) => {
                    let hits: BTreeSet<(String, String)> = response
                        .items
                        .iter()
                        .zip(&qualified)
                        .map(|(hit, name)| (name.clone(), hit.file_path.clone()))
                        .collect();
                    self.radius_attribution_gap(
                        edges.generation(),
                        edges.analysis(),
                        &hits,
                        RadiusSide::Callees,
                    )?
                }
                None => None,
            };
            let mut pack = crate::evidence::assemble(
                response,
                &qualified,
                edges.as_deref(),
                min_confidence,
                test_symbols,
                related_tests,
                &self.cancel,
            )?;
            pack.ranked_files = ranked_files;
            pack.coverage_gap = devmap_analyze::combine_reasons(coverage_gap, callee_gap);
            if let Some(scope) = pack.scope.as_mut() {
                scope.related_tests_outside_scope = outside_scope;
            }
            Ok(pack)
        })
    }

    /// Test files reaching the pack's implementation hits, nearest first.
    ///
    /// The same inbound walk as [`Self::affected_tests`], seeded with the
    /// implementation hits' qualified names (at most [`MAX_NEIGHBOR_TARGETS`],
    /// best-ranked first). A reached symbol is a test when its file is a test
    /// path — `affected_tests`' rule — *or* a test runner invokes it, so a
    /// `#[test] fn` beside the code it tests is found too. Tests that are
    /// already hits are dropped *before* budgeting, so the counters describe
    /// the list as returned.
    ///
    /// Returns the walk's coverage gap separately from the list's own
    /// `walk_incomplete`. It belongs to the pack — the hits' `called_by` share
    /// it — and folded into the list it buried the one clause about *this*
    /// walk — where it stopped.
    ///
    /// Under a `scope`, a reached test file outside it is left out and
    /// counted: the third value is how many distinct such files there were.
    /// The walk itself is not scoped — a test in scope that reaches a hit
    /// through code outside it is still found.
    #[allow(clippy::too_many_arguments)]
    fn evidence_related_tests(
        &self,
        edges: &GenerationEdges,
        response: &Response<SymbolHit>,
        qualified: &[String],
        test_symbols: &std::collections::HashSet<String>,
        token_budget: u32,
        min_confidence: f32,
        scope: Option<&crate::scope::ResolvedScope>,
    ) -> anyhow::Result<(Response<AffectedTest>, Option<String>, u32)> {
        let mut targets: Vec<String> = Vec::new();
        let mut hits: BTreeSet<(&str, &str)> = BTreeSet::new();
        for (hit, name) in response.items.iter().zip(qualified) {
            hits.insert((hit.file_path.as_str(), name.as_str()));
            let is_test = is_test_path(&hit.file_path) || test_symbols.contains(name);
            if !is_test && targets.len() < MAX_NEIGHBOR_TARGETS && !targets.contains(name) {
                targets.push(name.clone());
            }
        }
        if targets.is_empty() {
            return Ok((budget_take(Vec::new(), token_budget, |_| 0), None, 0));
        }
        let walk = self.blast_walk(edges, &targets, EVIDENCE_TEST_DEPTH, min_confidence)?;
        // Seeds are implementation hits by construction, so only the bands can
        // hold a test.
        let mut nearest: BTreeMap<String, (usize, BTreeSet<String>)> = BTreeMap::new();
        let mut outside_scope: BTreeSet<&str> = BTreeSet::new();
        for band in &walk.bands {
            for (symbol, file) in &band.members {
                let is_test = is_test_path(file) || test_symbols.contains(symbol);
                if !is_test || hits.contains(&(file.as_str(), symbol.as_str())) {
                    continue;
                }
                if scope.is_some_and(|scope| !scope.contains(file)) {
                    outside_scope.insert(file.as_str());
                    continue;
                }
                let entry = nearest
                    .entry(file.clone())
                    .or_insert((band.depth, BTreeSet::new()));
                entry.0 = entry.0.min(band.depth);
                entry.1.insert(symbol.clone());
            }
        }
        let mut tests: Vec<AffectedTest> = nearest
            .into_iter()
            .map(|(path, (depth, symbols))| AffectedTest {
                path,
                depth,
                reached_symbols: u32::try_from(symbols.len()).unwrap_or(u32::MAX),
                symbols: symbols.into_iter().take(AFFECTED_SYMBOL_SAMPLE).collect(),
            })
            .collect();
        tests.sort_by(|a, b| a.depth.cmp(&b.depth).then_with(|| a.path.cmp(&b.path)));
        let mut related = budget_take(tests, token_budget, affected_test_tokens);
        related.merge_honesty(crate::honesty::HonestySummary::from_traversal_stop(
            &walk.stop,
            walk.depth_cap,
            TRAVERSAL_MAX_NODES,
        ));
        let outside_scope = u32::try_from(outside_scope.len()).unwrap_or(u32::MAX);
        Ok((related, walk.coverage_gap, outside_scope))
    }

    /// The ask walk, with each shown hit's qualified name alongside it.
    ///
    /// `SymbolHit` carries the bare name, and a bare name cannot be joined
    /// against call edges — two files can each define `run`. The second vector
    /// is index-aligned with `response.items` and exists for that join.
    ///
    /// `shape` says which surface the walk answers for
    /// ([`crate::ask::AskShape`]). The evidence shape orders implementation
    /// Deep candidate symbol ranking for `ask` (FTS5 BM25 + bidirectional
    /// deterministic call-graph PPR + non-seed neighbor promotion), run in
    /// parallel with `dc-grep::ranked_search` over `lexical.bin` when a
    /// repository root is available, then fused with calibrated hybrid fusion
    /// before snippet budgeting (`fold_aware_take` / `budget_take`).
    ///
    /// The third value is the checked scope, `None` when unscoped or when no
    /// generation exists.
    #[allow(clippy::type_complexity)]
    fn ask_ranked(
        &self,
        query: &str,
        token_budget: u32,
        min_confidence: f32,
        shape: crate::ask::AskShape,
        scope: Option<&crate::scope::SymbolScope>,
        test_cell: &TestSymbols,
    ) -> anyhow::Result<(
        Response<SymbolHit>,
        Vec<String>,
        Vec<crate::evidence::RankedEvidenceFile>,
        Option<crate::scope::ResolvedScope>,
    )> {
        self.cancel.check()?;
        let min_confidence = devmap_store::checked_min_confidence(min_confidence)?;

        let wt_root = self
            .stacked
            .map(|s| s.worktree_root().to_string_lossy().into_owned());

        let mut resolved = if let Some(symbol_scope) = scope {
            let files_opt = if let Some(stacked) = self.stacked.filter(|s| s.has_delta_changes()) {
                stacked.latest_merged_files()?
            } else {
                self.store.latest_generation_files()?
            };
            let Some((_, base_root, files)) = files_opt else {
                return Ok((
                    unavailable_response(ResolutionAvailability::Unavailable {
                        reason: "no persisted generation is available".to_string(),
                    }),
                    Vec::new(),
                    Vec::new(),
                    None,
                ));
            };
            let root = wt_root.as_deref().or(base_root.as_deref());
            Some(symbol_scope.resolve(&files, root)?)
        } else {
            None
        };

        let query_terms = crate::ask::question_terms(query);
        let probe_terms = crate::semantic::coverage_note_terms(query);
        let candidate_limit =
            crate::ask::ASK_FTS_CANDIDATE_LIMIT.max(search_page_size(token_budget));
        let allowed_paths = resolved.as_ref().map(|r| r.files());

        // Resolve repository root up front so `dc-grep::ranked_search` can run
        // in parallel with `ask_fts_candidates` + PPR.
        let hybrid_root = wt_root
            .clone()
            .or_else(|| self.latest_repo_root().ok().flatten());
        let run_lexical = !query.trim().is_empty() && hybrid_root.is_some();

        // Check cancellation before querying `ask_fts` / `dc-grep`.
        self.cancel.check()?;
        let opts = devmap_store::AskFtsOptions {
            allowed_paths,
            allowed_kinds: None,
            names_only: false,
            need_bm25_stats: false,
        };

        let (lex_result, page_opt) = std::thread::scope(|thread_scope| {
            let lex_handle = if run_lexical {
                let root_path = PathBuf::from(hybrid_root.as_deref().unwrap_or_default());
                let query_owned = query.to_string();
                Some(
                    thread_scope
                        .spawn(move || crate::hybrid::ranked_lexical(&root_path, &query_owned)),
                )
            } else {
                None
            };

            let page_res = if let Some(stacked) = self.stacked.filter(|s| s.has_delta_changes()) {
                stacked.ask_fts_candidates(&query_terms, &probe_terms, candidate_limit, opts)
            } else {
                let mut page = self.store.ask_fts_candidates(
                    &query_terms,
                    &probe_terms,
                    candidate_limit,
                    opts,
                )?;
                if let (Some(ref mut p), Some(root)) = (&mut page, wt_root) {
                    p.repo_root = Some(root);
                }
                Ok(page)
            };

            let lex_res = lex_handle.map(|h| {
                h.join()
                    .unwrap_or_else(|_| Err("lexical search worker panicked".to_string()))
            });
            page_res.map(|page| (lex_res, page))
        })?;

        let Some(page) = page_opt else {
            return Ok((
                unavailable_response(ResolutionAvailability::Unavailable {
                    reason: "no persisted generation is available".to_string(),
                }),
                Vec::new(),
                Vec::new(),
                None,
            ));
        };

        if let Some(ref mut r) = resolved {
            r.report.symbols = page.scoped_symbols;
            r.report.corpus_symbols = page.corpus_symbols;
        }

        let (mut response, qualified, ranked_files) = self.ask_ranked_over(
            query,
            token_budget,
            min_confidence,
            shape,
            page,
            &probe_terms,
            scope,
            resolved.as_ref(),
            lex_result,
            test_cell,
        )?;
        response.scope = resolved.as_ref().map(|resolved| resolved.report.clone());
        Ok((response, qualified, ranked_files, resolved))
    }

    /// Deep candidate ranking over `ask_fts` and `ask_body_fts` BM25 candidates,
    /// bidirectional deterministic call-graph PPR, and optional calibrated
    /// hybrid fusion with `dc-grep::ranked_search`, followed by un-truncated
    /// `ranked_files` construction and snippet budgeting.
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn ask_ranked_over(
        &self,
        query: &str,
        token_budget: u32,
        min_confidence: f32,
        shape: crate::ask::AskShape,
        page: devmap_store::AskFtsPage,
        probe_terms: &[String],
        symbol_scope: Option<&crate::scope::SymbolScope>,
        scope: Option<&crate::scope::ResolvedScope>,
        lex_result: Option<Result<dc_grep::RankedResponse, String>>,
        test_cell: &TestSymbols,
    ) -> anyhow::Result<(
        Response<SymbolHit>,
        Vec<String>,
        Vec<crate::evidence::RankedEvidenceFile>,
    )> {
        let coverage_gap = search_coverage_gap(analysis_status_gap(page.analysis.as_ref()));
        if query.trim().is_empty() {
            let mut response = budget_take(Vec::new(), token_budget, |_| 0);
            if let Some(gap) = coverage_gap {
                response.add_honesty_caveat(crate::honesty::HonestyCaveat::coverage_gap(
                    crate::honesty::HonestyCategory::CoverageGap,
                    None,
                    gap,
                ));
            }
            attach_component_note(&mut response, empty_single_term_ask_note(query));
            return Ok((response, Vec::new(), Vec::new()));
        }

        self.cancel.check()?;
        let repo_root = page.repo_root.clone();

        // Evaluate `dc-grep::ranked_search` outcome and apply scope + freshness
        // checks before fusion.
        let mut lex_caveat: Option<crate::honesty::HonestyCaveat> = None;
        let mut lex_files: Vec<crate::hybrid::ScoredPath> = Vec::new();
        if let Some(res) = lex_result {
            match res {
                Err(err) => {
                    lex_caveat = Some(crate::honesty::HonestyCaveat::note(
                        crate::honesty::HonestyCategory::SearchScope,
                        crate::hybrid::lexical_unavailable_caveat(&err),
                    ));
                }
                // dc-grep answers a repository with no published `lexical.bin`
                // from a bounded live scan (`fallback_used`, nothing indexed)
                // rather than an error. That scan is not the body index this
                // fusion is calibrated against: it stops at a file and time
                // budget, and it reads whatever sits in the tree. `ask` keeps
                // its documented degradation instead: symbol and call-graph
                // ranking, with the caveat naming the missing index.
                Ok(lex_resp) if lex_resp.fallback_used && lex_resp.files_indexed == 0 => {
                    lex_caveat = Some(crate::honesty::HonestyCaveat::note(
                        crate::honesty::HonestyCategory::SearchScope,
                        crate::hybrid::lexical_unavailable_caveat(
                            "no published index for this repository",
                        ),
                    ));
                }
                Ok(lex_resp) => {
                    if !lex_resp.files.is_empty() && lex_resp.stale_files == lex_resp.files.len() {
                        lex_caveat = Some(crate::honesty::HonestyCaveat::coverage_gap(
                            crate::honesty::HonestyCategory::StaleStore,
                            None,
                            crate::hybrid::lexical_stale_caveat(),
                        ));
                    } else {
                        for hit in lex_resp.files {
                            if hit.stale {
                                continue;
                            }
                            if !lexical_path_in_scope(&hit.path, symbol_scope, scope) {
                                continue;
                            }
                            lex_files.push(crate::hybrid::ScoredPath::with_score(
                                hit.path,
                                f64::from(hit.score),
                            ));
                        }
                    }
                }
            }
        }

        // Rank `devmap ask` symbol candidates deeply (before any token_budget
        // or fold_aware_take truncation).
        let (mut symbols, mut ordered, mut total_matches, coverage_note) =
            if page.scoped_symbols == 0 || page.candidates.is_empty() {
                (Vec::new(), Vec::new(), 0u32, None)
            } else {
                self.ask_symbol_candidates(min_confidence, page, probe_terms, scope, test_cell)?
            };

        if ordered.is_empty() && lex_files.is_empty() {
            let mut response = budget_take(Vec::new(), token_budget, |_| 0);
            if let Some(gap) = coverage_gap {
                response.add_honesty_caveat(crate::honesty::HonestyCaveat::coverage_gap(
                    crate::honesty::HonestyCategory::CoverageGap,
                    None,
                    gap,
                ));
            }
            if let Some(gap) = empty_ask_gap(query) {
                response.add_honesty_caveat(crate::honesty::HonestyCaveat::coverage_gap(
                    crate::honesty::HonestyCategory::SearchScope,
                    None,
                    gap,
                ));
            }
            if let Some(caveat) = lex_caveat {
                response.add_honesty_caveat(caveat);
            }
            attach_component_note(&mut response, empty_single_term_ask_note(query));
            if !query.trim().is_empty() {
                response.recovery = Some(crate::recovery::ask_empty_hint(query.trim()));
            }
            return Ok((response, Vec::new(), Vec::new()));
        }

        // Calibrated hybrid fusion when `dc-grep::ranked_search` returned fresh
        // in-scope hits: fuse deep file lists BEFORE `implementation_first`,
        // `ranked_files`, and snippet budgeting (`fold_aware_take` / `budget_take`).
        if !lex_files.is_empty() {
            let (fused_symbols, fused_ordered, fused_total) = self.fuse_ask_with_lexical(
                symbols,
                ordered,
                total_matches,
                &lex_files,
                repo_root.as_deref(),
            )?;
            symbols = fused_symbols;
            ordered = fused_ordered;
            total_matches = fused_total;
        }

        // The evidence shape puts implementation ahead of tests and records the
        // full un-truncated ranked file list before snippet budgeting; plain
        // `ask` keeps fused score order and needs no test set.
        let (ordered, ranked_files) = match shape {
            crate::ask::AskShape::Evidence => {
                let test_symbols = self.test_symbols_once(test_cell)?;
                let ordered = crate::ask::implementation_first(&symbols, ordered, test_symbols);
                let ranked_files = crate::evidence::build_ranked_files(
                    &symbols,
                    &ordered,
                    test_symbols,
                    crate::evidence::EVIDENCE_MAX_RANKED_FILES,
                );
                (ordered, ranked_files)
            }
            crate::ask::AskShape::Hits => (ordered, Vec::new()),
        };

        let (mut response, qualified) = self.ask_hits_from_seeds(
            &symbols,
            &ordered,
            total_matches,
            repo_root.as_deref(),
            token_budget,
            coverage_gap,
            coverage_note,
            shape.fold_aware(),
        )?;
        if let Some(caveat) = lex_caveat {
            response.add_honesty_caveat(caveat);
        }
        Ok((response, qualified, ranked_files))
    }

    /// Deep symbol-graph candidate ranking over `ask_fts` + `ask_body_fts` BM25
    /// candidates: bidirectional deterministic call-graph PPR, non-seed
    /// neighbor promotion, and lexical fallback with honesty caveat when all
    /// call edges touching the seeds sit below `min_confidence`.
    #[allow(clippy::type_complexity)]
    fn ask_symbol_candidates(
        &self,
        min_confidence: f32,
        page: devmap_store::AskFtsPage,
        probe_terms: &[String],
        scope: Option<&crate::scope::ResolvedScope>,
        test_cell: &TestSymbols,
    ) -> anyhow::Result<(Vec<StoredSymbol>, Vec<(usize, f32)>, u32, Option<String>)> {
        const MIN_PROMOTED_NORM_PPR: f32 = 0.05;
        let generation = page.generation;
        let total_matches = page.total_matches;

        // Compute `coverage_note` on the BM25 head before graph re-ranking,
        // using FTS5 term-presence probes (`page.present_terms`) and the
        // pre-tokenized columns already returned for the top candidates.
        let coverage_note = if probe_terms.is_empty() {
            None
        } else {
            let (present, absent): (Vec<&String>, Vec<&String>) = probe_terms
                .iter()
                .partition(|term| page.present_terms.contains(term.as_str()));
            let head_len = page.candidates.len().min(crate::ask::ASK_COVERAGE_HEAD);
            let best = page
                .candidates
                .iter()
                .take(head_len)
                .map(|cand| {
                    let mut doc_terms: std::collections::HashSet<&str> =
                        std::collections::HashSet::new();
                    for col in [
                        &cand.name_tokens,
                        &cand.qualified_name_tokens,
                        &cand.docstring_tokens,
                        &cand.body_tokens,
                    ] {
                        for tok in col.split_whitespace() {
                            doc_terms.insert(tok);
                        }
                    }
                    present
                        .iter()
                        .filter(|term| doc_terms.contains(term.as_str()))
                        .count()
                })
                .max()
                .unwrap_or(0);
            crate::semantic::coverage_note_from_parts(
                probe_terms,
                &present,
                &absent,
                best,
                head_len,
            )
        };

        let mut symbols: Vec<StoredSymbol> = Vec::with_capacity(page.candidates.len());
        let mut scored: Vec<(usize, f32)> = Vec::with_capacity(page.candidates.len());
        for (pos, cand) in page.candidates.into_iter().enumerate() {
            symbols.push(cand.symbol);
            scored.push((pos, cand.score));
        }

        let seed_positions: Vec<usize> = scored.iter().map(|(position, _)| *position).collect();
        let seed_names: Vec<String> = seed_positions
            .iter()
            .map(|&position| symbols[position].qualified_name.clone())
            .collect();

        let Some(edges) = self.generation_edges()? else {
            return Ok((symbols, scored, total_matches, coverage_note));
        };

        let (nodes, weighted_adj, any_call_touched_seed, admitted_call_touched_seed) =
            crate::ask::call_neighborhood_weighted_adjacency(
                &edges,
                &seed_names,
                scope,
                min_confidence,
                &self.cancel,
            )?;

        // Preserve deterministic edge provenance by excluding sub-floor edges
        // from PPR, while returning lexical seed hits with an explicit honesty
        // caveat rather than withholding the full response.
        if any_call_touched_seed && !admitted_call_touched_seed {
            let caveat = devmap_analyze::combine_reasons(
                coverage_note,
                Some(crate::ask::confidence_fallback_reason()),
            );
            return Ok((symbols, scored, total_matches, caveat));
        }

        let mut personalization = vec![0.0; nodes.len()];
        let mut node_rank: std::collections::HashMap<&str, usize> =
            std::collections::HashMap::with_capacity(nodes.len());
        for (i, name) in nodes.iter().enumerate() {
            node_rank.insert(name.as_str(), i);
        }
        let mut seed_qualified: std::collections::HashSet<&str> =
            std::collections::HashSet::with_capacity(seed_names.len());
        for &(position, score) in &scored {
            let name = symbols[position].qualified_name.as_str();
            seed_qualified.insert(name);
            if let Some(&i) = node_rank.get(name) {
                personalization[i] = score;
            }
        }

        let ranks = crate::ask::personalized_pagerank_weighted(
            &weighted_adj,
            &personalization,
            &self.cancel,
        )?;
        let normalise = |value: f32, max: f32| {
            if max > 0.0 && value.is_finite() {
                value / max
            } else {
                0.0
            }
        };
        let max_lexical = scored
            .iter()
            .map(|(_, score)| *score)
            .fold(0.0f32, f32::max);
        let max_graph = ranks.iter().copied().fold(0.0f32, f32::max);

        let mut ordered: Vec<(usize, f32)> = scored
            .iter()
            .map(|&(position, lexical)| {
                let name = symbols[position].qualified_name.as_str();
                let rank = node_rank.get(name).map(|&i| ranks[i]).unwrap_or(0.0);
                let blended = crate::ask::ASK_LEXICAL_WEIGHT * normalise(lexical, max_lexical)
                    + (1.0 - crate::ask::ASK_LEXICAL_WEIGHT) * normalise(rank, max_graph);
                (position, blended)
            })
            .collect();

        // Promote non-seed deterministic call-graph neighbors (both inbound
        // callers and outbound callees) with high PPR mass, excluding test
        // symbols/files (which `ask --evidence` surfaces separately under
        // `related_tests`) and secret paths (whose source is withheld and
        // which should only appear when matched directly by the query).
        if max_graph > 0.0 {
            let test_symbols = self.test_symbols_once(test_cell)?;
            let mut promoted: Vec<(&str, f32)> = nodes
                .iter()
                .enumerate()
                .filter_map(|(i, name)| {
                    if seed_qualified.contains(name.as_str())
                        || test_symbols.contains(name.as_str())
                    {
                        return None;
                    }
                    let norm_ppr = normalise(ranks[i], max_graph);
                    if norm_ppr >= MIN_PROMOTED_NORM_PPR {
                        Some((name.as_str(), norm_ppr))
                    } else {
                        None
                    }
                })
                .collect();
            promoted.sort_by(|a, b| {
                b.1.partial_cmp(&a.1)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.0.cmp(b.0))
            });
            promoted.truncate(crate::ask::ASK_MAX_PROMOTED_NEIGHBORS);

            if !promoted.is_empty() {
                let promoted_names: Vec<String> = promoted
                    .iter()
                    .map(|(name, _)| (*name).to_string())
                    .collect();
                let resolved_neighbors = if let Some(stacked) =
                    self.stacked.filter(|s| s.has_delta_changes())
                {
                    stacked.symbols_by_qualified_names_in_generation(generation, &promoted_names)?
                } else {
                    self.store
                        .symbols_by_qualified_names_in_generation(generation, &promoted_names)?
                };
                let mut by_qname: std::collections::HashMap<String, Vec<StoredSymbol>> =
                    std::collections::HashMap::new();
                for sym in resolved_neighbors {
                    if scope.is_some_and(|s| !s.contains(&sym.path))
                        || is_test_path(&sym.path)
                        || devmap_extract::secret::is_secret_path(&sym.path)
                        || test_symbols.contains(&sym.qualified_name)
                    {
                        continue;
                    }
                    by_qname
                        .entry(sym.qualified_name.clone())
                        .or_default()
                        .push(sym);
                }
                for (name, norm_ppr) in promoted {
                    if let Some(mut syms) = by_qname.remove(name) {
                        syms.sort_by(|a, b| {
                            a.path
                                .cmp(&b.path)
                                .then_with(|| a.span_start.cmp(&b.span_start))
                        });
                        let score = (1.0 - crate::ask::ASK_LEXICAL_WEIGHT) * norm_ppr;
                        if let Some(sym) = syms.into_iter().next() {
                            let pos = symbols.len();
                            symbols.push(sym);
                            ordered.push((pos, score));
                        }
                    }
                }
            }
        }

        ordered.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| symbols[a.0].path.cmp(&symbols[b.0].path))
                .then_with(|| {
                    symbols[a.0]
                        .qualified_name
                        .cmp(&symbols[b.0].qualified_name)
                })
                .then_with(|| a.0.cmp(&b.0))
        });

        let total = total_matches.max(u32::try_from(ordered.len()).unwrap_or(u32::MAX));
        Ok((symbols, ordered, total, coverage_note))
    }

    /// Load indexed symbols for a set of repository-relative file paths from
    /// either the stacked worktree store or the flat base store.
    fn load_symbols_for_files(
        &self,
        files: &BTreeSet<String>,
    ) -> anyhow::Result<Vec<StoredSymbol>> {
        if files.is_empty() {
            return Ok(Vec::new());
        }
        if let Some(stacked) = self.stacked.filter(|s| s.has_delta_changes()) {
            let mut out = Vec::new();
            for path in files {
                self.cancel.check()?;
                out.extend(stacked.symbols_for_file(path)?);
            }
            return Ok(out);
        }
        let paths: Vec<&str> = files.iter().map(String::as_str).collect();
        let Some(pages) = self.store.latest_symbols_for_files(&paths)? else {
            return Ok(Vec::new());
        };
        Ok(pages.rows_by_path.into_values().flatten().collect())
    }

    /// Fuse deep `devmap ask` file rankings with `dc-grep::ranked_search`
    /// results using calibrated hybrid fusion, materializing symbol or
    /// file-level entries for body-text-only files surfaced by `dc-grep`.
    #[allow(clippy::type_complexity)]
    fn fuse_ask_with_lexical(
        &self,
        mut symbols: Vec<StoredSymbol>,
        ordered: Vec<(usize, f32)>,
        total_matches: u32,
        lex_files: &[crate::hybrid::ScoredPath],
        repo_root: Option<&str>,
    ) -> anyhow::Result<(Vec<StoredSymbol>, Vec<(usize, f32)>, u32)> {
        // Group `ask` symbols by file in score order to build the deep file list.
        let mut ask_file_list: Vec<crate::hybrid::ScoredPath> = Vec::new();
        let mut by_file: std::collections::HashMap<String, Vec<(usize, f32)>> =
            std::collections::HashMap::new();
        for (pos, score) in ordered {
            let path = symbols[pos].path.clone();
            let entry = by_file.entry(path.clone()).or_default();
            if entry.is_empty() && ask_file_list.len() < crate::hybrid::HYBRID_CANDIDATE_DEPTH {
                ask_file_list.push(crate::hybrid::ScoredPath::with_score(
                    path,
                    f64::from(score),
                ));
            }
            entry.push((pos, score));
        }

        let fused_files = crate::hybrid::fuse_calibrated(
            &[lex_files, &ask_file_list],
            &crate::hybrid::FusionConfig::default(),
        );

        // Batch-load indexed symbols for body-text-only files surfaced by
        // `dc-grep` that had no `ask_fts` symbol hit.
        let missing_files: BTreeSet<String> = fused_files
            .iter()
            .take(crate::hybrid::HYBRID_CANDIDATE_DEPTH)
            .filter(|(path, _)| !by_file.contains_key(path))
            .map(|(path, _)| path.clone())
            .collect();
        let mut store_by_file: std::collections::HashMap<String, Vec<StoredSymbol>> =
            std::collections::HashMap::new();
        for sym in self.load_symbols_for_files(&missing_files)? {
            store_by_file.entry(sym.path.clone()).or_default().push(sym);
        }

        let mut fused_ordered: Vec<(usize, f32)> = Vec::new();
        for (file_path, fused_score) in fused_files {
            if let Some(entries) = by_file.remove(&file_path) {
                for (rank_in_file, (pos, _)) in entries.into_iter().enumerate() {
                    // Keep file-level fused order authoritative while preserving
                    // within-file symbol order.
                    let sym_score =
                        (fused_score * (1.0 - 1e-4 * (rank_in_file.min(500) as f64))) as f32;
                    fused_ordered.push((pos, sym_score));
                }
            } else if let Some(mut file_syms) = store_by_file.remove(&file_path) {
                if !file_syms.is_empty() {
                    // Pick the best representative symbol (preferring exported
                    // non-module symbol, else first symbol).
                    let best_idx = file_syms
                        .iter()
                        .position(|s| s.is_exported && s.kind != "module" && s.kind != "file")
                        .or_else(|| {
                            file_syms
                                .iter()
                                .position(|s| s.kind != "module" && s.kind != "file")
                        })
                        .unwrap_or(0);
                    let rep = file_syms.swap_remove(best_idx);
                    let pos = symbols.len();
                    symbols.push(rep);
                    fused_ordered.push((pos, fused_score as f32));
                }
            } else if let Some(synthetic) = synthetic_file_symbol(&file_path, repo_root) {
                let pos = symbols.len();
                symbols.push(synthetic);
                fused_ordered.push((pos, fused_score as f32));
            }
        }

        let total = total_matches.max(u32::try_from(fused_ordered.len()).unwrap_or(u32::MAX));
        Ok((symbols, fused_ordered, total))
    }

    #[allow(clippy::too_many_arguments)]
    fn ask_hits_from_seeds(
        &self,
        symbols: &[StoredSymbol],
        ordered: &[(usize, f32)],
        total_matches: u32,
        repo_root: Option<&str>,
        token_budget: u32,
        coverage_gap: Option<String>,
        extra_gap: Option<String>,
        fold_aware: bool,
    ) -> anyhow::Result<(Response<SymbolHit>, Vec<String>)> {
        let total = total_matches.max(u32::try_from(ordered.len()).unwrap_or(u32::MAX));
        let mut hits = Vec::new();
        let mut qualified = Vec::new();
        for &(position, score) in ordered.iter().take(search_page_size(token_budget)) {
            self.cancel.check()?;
            qualified.push(symbols[position].qualified_name.clone());
            hits.push(hit_from_stored(
                symbols[position].clone(),
                repo_root,
                token_budget,
                score,
            ));
        }
        let mut response = if fold_aware {
            crate::evidence::fold_aware_take(hits, token_budget)
        } else {
            budget_take(hits, token_budget, search_hit_tokens)
        };
        response.total = total;
        response.hidden = total.saturating_sub(response.shown);
        response.truncated = response.hidden > 0;
        if let Some(gap) = coverage_gap {
            response.add_honesty_caveat(crate::honesty::HonestyCaveat::coverage_gap(
                crate::honesty::HonestyCategory::CoverageGap,
                None,
                gap,
            ));
        }
        if let Some(gap) = extra_gap {
            response.add_honesty_caveat(crate::honesty::HonestyCaveat::coverage_gap(
                crate::honesty::HonestyCategory::SearchScope,
                None,
                gap,
            ));
        }
        // Both takes keep a prefix, so the names stay aligned by truncation.
        qualified.truncate(response.items.len());
        Ok((response, qualified))
    }

    /// What the map cost against what reading files would have.
    ///
    /// Sizes come from the files on disk, resolved against the generation's
    /// `repo_root`. Files that cannot be read are counted separately rather
    /// than treated as zero bytes: a corpus figure that silently omits what it
    /// could not open understates the alternative and flatters the map.
    ///
    /// **A prune that lands mid-call.** The indexed-file list is the latest
    /// generation read in one snapshot ([`Store::latest_generation_paths`]), the
    /// same property `keyword_page` has, so a prune committed after the pin is
    /// invisible to it: the report describes the generation that was latest
    /// when the call began, whole. That is why `savings` neither retries nor
    /// errors (a refusal for a store that was only being pruned is what the
    /// earlier `latest_generation_id()` then `list_generation_paths(id)` pair
    /// returned). The optional `query` part is a separate `search` and keeps
    /// `search`'s own pruned-generation reporting.
    pub fn savings(&self, query: Option<&str>, token_budget: u32) -> anyhow::Result<SavingsReport> {
        let repo_root = self.latest_repo_root()?;
        let resolve = |path: &str| -> PathBuf {
            match &repo_root {
                Some(root) if !Path::new(path).is_absolute() => Path::new(root).join(path),
                _ => PathBuf::from(path),
            }
        };
        let size_of =
            |path: &str| -> Option<u64> { std::fs::metadata(resolve(path)).ok().map(|m| m.len()) };

        let indexed_paths = if let Some(stacked) = self.stacked {
            stacked
                .all_indexed_files()?
                .map(|(_, _, files)| files.into_iter().map(|(p, _)| p).collect())
                .unwrap_or_default()
        } else {
            // One snapshot: see "A prune that lands mid-call" above.
            self.store
                .latest_generation_paths()?
                .map(|(_, paths)| paths)
                .unwrap_or_default()
        };
        let mut corpus_bytes = 0u64;
        let mut corpus_files_unreadable = 0usize;
        for path in &indexed_paths {
            match size_of(path) {
                Some(bytes) => corpus_bytes = corpus_bytes.saturating_add(bytes),
                None => corpus_files_unreadable += 1,
            }
        }

        let repo_map_bytes = repo_root
            .as_ref()
            .map(devmap_extract::paths::repo_map_path)
            .and_then(|path| std::fs::metadata(path).ok())
            .map(|m| m.len());

        let query_savings = match query {
            None => None,
            Some(text) => {
                let response = self.search(Request {
                    query: text.to_string(),
                    token_budget,
                    min_confidence: 0.0,
                    max_depth: 1,
                })?;
                let mut named: BTreeSet<&str> = BTreeSet::new();
                for hit in &response.items {
                    named.insert(hit.file_path.as_str());
                }
                let mut files_bytes = 0u64;
                let mut files_unreadable = 0usize;
                for path in &named {
                    match size_of(path) {
                        Some(bytes) => files_bytes = files_bytes.saturating_add(bytes),
                        None => files_unreadable += 1,
                    }
                }
                Some(QuerySavings {
                    query: text.to_string(),
                    hits: response.items.len(),
                    answer_tokens: response.tokens_used,
                    files_named: named.len(),
                    files_bytes,
                    files_unreadable,
                })
            }
        };

        Ok(SavingsReport {
            basis: format!("estimated as bytes / {BYTES_PER_TOKEN}; not a tokenizer count"),
            indexed_files: indexed_paths.len(),
            corpus_bytes,
            corpus_files_unreadable,
            repo_map_bytes,
            query: query_savings,
        })
    }

    /// What `new_source` would do to the graph if it were written to `path`.
    ///
    /// Nothing is written and no generation is created. The buffer is extracted
    /// in memory and diffed against the stored extraction for the same path.
    ///
    /// A buffer that fails to parse produces no symbols, and diffing that
    /// against a real file reports every symbol as removed and every caller as
    /// breaking. That output is indistinguishable from a genuine mass deletion
    /// and is the single most likely thing to be produced by a half-typed edit,
    /// which is exactly when an agent would be asking. So a failed parse
    /// returns `delta_available: false` and no symbols at all.
    ///
    /// Requires the `parse` feature. Every other query on this engine answers
    /// from a persisted map; this one has to parse a buffer that was never
    /// indexed, so it is the one surface that genuinely needs the grammars.
    #[cfg(feature = "parse")]
    pub fn preview(
        &self,
        path: &str,
        new_source: &str,
        token_budget: u32,
        min_confidence: f32,
    ) -> anyhow::Result<PreviewReport> {
        self.exit(|| {
            if new_source.len() as u64 > devmap_extract::MAX_SOURCE_BYTES {
                anyhow::bail!("preview source exceeds the 1 MiB source ceiling");
            }
            // Containment and canonical repository-relative normalization run
            // before extraction and any store/disk reads so `./`, `//`, `\`,
            // and in-root absolute paths resolve to the exact store key.
            let source_root = self.latest_repo_root()?;
            let contained = contained_repo_path(source_root.as_deref(), path)?;
            let canonical_path = contained.repo_relative.as_str();

            let candidate = devmap_extract::extract_file(canonical_path, new_source);
            let parse_status = parse_status_name(&candidate.parse_outcome).to_string();

            let empty_callers = || Response {
                index_state: IndexState::Ready,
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
                unreachable_files_detailed: None,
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

            // `Skipped` is here for the same reason `Failed` is, and the reason is
            // the sentence below rather than the variant: a file that yielded no
            // symbols cannot be diffed against one that did without the diff
            // reading as a deletion of every symbol in it. Which of the two
            // produced the empty symbol list does not change that.
            if let ParseOutcome::Failed { reason } | ParseOutcome::Skipped { reason } =
                &candidate.parse_outcome
            {
                let degraded_reason = Some(format!(
                    "the buffer was not parsed ({reason}); no delta is reported, \
                     because an unparsed file yields no symbols and would read \
                     as a deletion of every symbol in it"
                ));
                let broken_callers = empty_callers();
                let completeness = preview_completeness(
                    &broken_callers,
                    &parse_status,
                    degraded_reason.as_deref(),
                );
                return Ok(PreviewReport {
                    index_state: IndexState::Ready,
                    recovery_action: None,
                    completeness,
                    file_path: canonical_path.to_string(),
                    parse_status,
                    delta_available: false,
                    file_is_indexed: self.latest_extraction_for_path(canonical_path)?.is_some(),
                    compared_against: "nothing".to_string(),
                    degraded_reason,
                    symbols: Vec::new(),
                    bodies_not_compared: 0,
                    ambiguous_callers: 0,
                    broken_callers,
                });
            }

            // The "before" side is extracted from the file on disk, not read back
            // from the store. Two reasons: the stored extraction has been through
            // `for_durable_store`, and more importantly the user is editing the
            // file that is on disk — diffing against a generation built from an
            // older commit would report their own already-saved work as part of the
            // candidate change. The store is still consulted, but only for the
            // caller graph, where being a generation behind is a known and stated
            // property rather than a wrong diff.
            let file_is_indexed = self.latest_extraction_for_path(canonical_path)?.is_some();
            // `.ok()` here used to collapse two different facts into one. "There is
            // no such file" and "the file is there and I could not read it"
            // (non-UTF-8, EACCES, EISDIR) both became `None`, and `None` means
            // `compared_against: "nothing"` — documented as *no such file, so every
            // symbol is an addition*.
            //
            // The consequence is the worst shape this repository has: a genuine
            // removal **disappears**. Same edit, same file — readable, the report
            // says `symbols: ["beta:Removed"]`; unreadable, it says
            // `["mod.py:Added", "alpha:Added"]` with `degraded_reason: null` and
            // `delta_available: true`. The caller is handed a clean bill of health
            // by a comparison that never ran.
            let (on_disk, read_failure) = match devmap_extract::safe_fs::read_repo_source(
                source_root.as_deref().map(Path::new),
                canonical_path,
                devmap_extract::MAX_SOURCE_BYTES,
            ) {
                Ok(source) => (Some(source), None),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => (None, None),
                Err(err) => (None, Some(err)),
            };
            let compared_against = match (&on_disk, &read_failure) {
                (Some(_), _) => "disk",
                // A third value, never a reuse of `nothing`. A consumer keying off
                // `nothing` to mean "new file" must not be handed this case.
                (None, Some(_)) => "unreadable",
                (None, None) => "nothing",
            };
            let previous = on_disk
                .as_deref()
                .map(|source| devmap_extract::extract_file(canonical_path, source).symbols)
                .unwrap_or_default();

            let mut old_by_name: BTreeMap<&str, &ExtractedSymbol> = BTreeMap::new();
            for symbol in &previous {
                old_by_name.insert(symbol.qualified_name.as_str(), symbol);
            }
            let mut new_by_name: BTreeMap<&str, &ExtractedSymbol> = BTreeMap::new();
            for symbol in &candidate.symbols {
                new_by_name.insert(symbol.qualified_name.as_str(), symbol);
            }

            let withheld = devmap_extract::secret::is_secret_path(canonical_path)
                .then(|| devmap_extract::secret::WITHHELD_SECRET_PATH.to_string());

            let mut symbols: Vec<PreviewSymbol> = Vec::new();
            let mut bodies_not_compared = 0usize;
            for (qualified, now) in &new_by_name {
                match old_by_name.get(qualified) {
                    None => symbols.push(PreviewSymbol {
                        file_path: canonical_path.to_string(),
                        symbol_name: now.name.clone(),
                        qualified_name: now.qualified_name.clone(),
                        kind: now.kind.as_str().to_string(),
                        change: PreviewChange::Added,
                        was: None,
                        now: now.signature.clone(),
                        withheld: None,
                    }),
                    Some(was) => {
                        // Declaration first: that is what a caller binds to, and a
                        // changed declaration outranks whatever the body did.
                        //
                        // `ExtractedSymbol::signature` is not used for this. It is
                        // populated by only one grammar in this workspace — 80 of
                        // ~2,300 sampled symbols, all Go — so comparing it makes
                        // every Python, Rust and TypeScript signature change look
                        // like a body change. The declaration hash is computed from
                        // the tree and works wherever the grammar names a body.
                        let declaration_moved = match (was.declaration_hash, now.declaration_hash) {
                            (Some(a), Some(b)) => Some(a != b),
                            _ => None,
                        };
                        let change = match declaration_moved {
                            Some(true) => PreviewChange::SignatureChanged,
                            Some(false) | None => match (was.body_signature, now.body_signature) {
                                (Some(a), Some(b)) if a.exact != b.exact => {
                                    if declaration_moved.is_none() {
                                        // The body moved and nothing could tell
                                        // whether the declaration did. Reported as
                                        // the caller-affecting case, because
                                        // under-reporting a break is the costlier
                                        // error of the two.
                                        PreviewChange::Changed
                                    } else {
                                        PreviewChange::BodyChanged
                                    }
                                }
                                (Some(_), Some(_)) => continue,
                                // Bodies not comparable. With an unchanged
                                // declaration there is nothing to report; without
                                // one, nothing was compared at all.
                                _ => {
                                    bodies_not_compared += 1;
                                    continue;
                                }
                            },
                        };
                        symbols.push(PreviewSymbol {
                            file_path: canonical_path.to_string(),
                            symbol_name: now.name.clone(),
                            qualified_name: now.qualified_name.clone(),
                            kind: now.kind.as_str().to_string(),
                            change,
                            was: if withheld.is_some() {
                                None
                            } else {
                                was.signature.clone()
                            },
                            now: now.signature.clone(),
                            withheld: withheld.clone(),
                        });
                    }
                }
            }
            for (qualified, was) in &old_by_name {
                if new_by_name.contains_key(qualified) {
                    continue;
                }
                symbols.push(PreviewSymbol {
                    file_path: canonical_path.to_string(),
                    symbol_name: was.name.clone(),
                    qualified_name: was.qualified_name.clone(),
                    kind: was.kind.as_str().to_string(),
                    change: PreviewChange::Removed,
                    was: if withheld.is_some() {
                        None
                    } else {
                        was.signature.clone()
                    },
                    now: None,
                    withheld: withheld.clone(),
                });
            }
            symbols.sort_by(|a, b| {
                (a.change as u8, &a.qualified_name).cmp(&(b.change as u8, &b.qualified_name))
            });

            // Only removals and re-declarations can break a caller. A body change
            // moves behaviour without touching the call site, and listing its
            // callers would bury the cases that actually stop compiling.
            let at_risk: Vec<String> = symbols
                .iter()
                .filter(|s| {
                    matches!(
                        s.change,
                        PreviewChange::Removed
                            | PreviewChange::SignatureChanged
                            | PreviewChange::Changed
                    )
                })
                // Qualified, not bare. Every `target_symbol` in `generation_edges`
                // is `path::Name` — matching on the bare name finds nothing at all,
                // and "no calls are affected" is a perfectly plausible-looking way
                // for this feature to do nothing.
                .map(|s| s.qualified_name.clone())
                .collect();
            // One snapshot for the list and the denominator it is measured
            // against. Read separately they could describe two generations, and the
            // `saturating_sub` below turns that into silence: when the newer
            // generation holds fewer callers the difference clamps to zero and this
            // reports that the confidence floor hid nothing. Drawn from one
            // generation the floored set is a subset of the unfiltered one, so the
            // subtraction cannot underflow at all.
            let page = if let Some(stacked) = self.stacked {
                stacked.callers_page(&at_risk, canonical_path, min_confidence, &self.cancel)?
            } else {
                self.store
                    .callers_page(&at_risk, canonical_path, min_confidence)?
            };
            let (caller_edges, total_unfiltered, generation) = match page {
                Some(page) => (page.callers, page.total_unfiltered, Some(page.generation)),
                None => (Vec::new(), 0, None),
            };
            let callers: Vec<PreviewCaller> = caller_edges
                .into_iter()
                .map(|edge| PreviewCaller {
                    target_symbol: edge.target_symbol,
                    caller_file: edge.source_file,
                    caller_symbol: edge.source_symbol,
                    confidence: edge.confidence,
                })
                .collect();
            // What the floor excluded. Reported rather than dropped: a symbol with
            // no confident callers and 900 ambiguous ones is not the same situation
            // as one nothing references, and the difference decides whether a
            // reader should go and look.
            // Counted, not built. This asked for every caller edge at floor 0.0 —
            // six `String` allocations per row — solely to take `.len()`. On this
            // repository the busiest symbol has 918 callers, so previewing a file
            // that declares one materialised ~1,836 rows and kept none of them.
            let ambiguous_callers = total_unfiltered.saturating_sub(callers.len());

            let degraded_reason = match &candidate.parse_outcome {
                ParseOutcome::Partial { .. } => Some(
                    "the buffer parsed with errors; a symbol inside an error region \
                 is invisible to extraction and will appear here as removed"
                        .to_string(),
                ),
                ParseOutcome::Fallback { .. } => Some(
                    "the buffer's language has no linked grammar, so declarations \
                 were recovered by pattern and carry no bodies; body changes \
                 cannot be detected"
                        .to_string(),
                ),
                _ => None,
            };

            // A read that failed outranks a parse note: without the previous
            // content there is no comparison at all, so the delta is not merely
            // "to be read with care", it is absent. `delta_available: false` is the
            // gate the model documents for exactly this, and stating the errno is
            // what lets a caller tell a permissions problem from a binary file.
            let (delta_available, degraded_reason) = match read_failure {
                Some(err) => (
                    false,
                    Some(format!(
                        "the file on disk could not be read ({err}), so the buffer was compared \
against nothing and no symbol can be reported as removed; this is not a clean delta"
                    )),
                ),
                None => (true, degraded_reason),
            };

            let mut broken_callers = budget_take(callers, token_budget, |_| PREVIEW_CALLER_TOKENS);
            // Match `Engine::impact` honesty guarantees: when at-risk symbols
            // exist on an indexed generation, attach unresolved namesake
            // candidates and corpus parse failures so zero confident callers
            // cannot masquerade as a proven-safe edit.
            if delta_available && !at_risk.is_empty() {
                if let Some(generation) = generation {
                    let starts: Vec<(String, String)> = at_risk
                        .iter()
                        .map(|qualified| (qualified.clone(), canonical_path.to_string()))
                        .collect();
                    self.attach_unresolved_namesakes_for_starts(
                        generation,
                        &at_risk,
                        &starts,
                        token_budget,
                        &mut broken_callers,
                    )?;
                    self.note_failed_parses(&mut broken_callers)?;
                }
            }

            let completeness =
                preview_completeness(&broken_callers, &parse_status, degraded_reason.as_deref());
            Ok(PreviewReport {
                index_state: IndexState::Ready,
                recovery_action: None,
                completeness,
                file_path: canonical_path.to_string(),
                parse_status,
                delta_available,
                file_is_indexed,
                compared_against: compared_against.to_string(),
                degraded_reason,
                symbols,
                bodies_not_compared,
                ambiguous_callers,
                broken_callers,
            })
        })
    }
}

fn diagnostics_completeness(
    dead: &Response<devmap_analyze::DeadSymbolReport>,
    unwired: &UnwiredReport,
    clones: &CloneReport,
    graph_intel: &DiagnosticsGraphIntel,
    delta_basis: Option<&DeltaBasis>,
    freshness: SourceFreshness,
) -> CompositeCompleteness {
    let mut completeness = CompositeCompleteness::from_responses([
        ResponseCompleteness::from(dead),
        ResponseCompleteness::from(&clones.groups),
    ]);
    completeness.source_freshness = freshness;
    completeness.truncated |= unwired.truncated
        || graph_intel.god_nodes_truncated
        || graph_intel.circular_imports_truncated
        || graph_intel.hotspots_truncated
        || graph_intel.hotspots_churn_truncated
        || dead.dead_clusters_truncated > 0;
    if let Some(reason) = dead.dead_clusters_incomplete.as_deref() {
        completeness.push_legacy_reason(reason);
    }
    if let Some(reason) = unwired.incomplete_reason.as_deref() {
        completeness.push_legacy_reason(reason);
    }
    if let Some(reason) = graph_intel.incomplete_reason.as_deref() {
        completeness.push_legacy_reason(reason);
    }
    if clones.lsh_incomplete {
        completeness.push_caveat(crate::honesty::HonestyCaveat::coverage_gap(
            crate::honesty::HonestyCategory::CoverageGap,
            Some(clones.lsh_candidates_affected),
            format!(
                "near-clone LSH skipped {} oversized bucket(s) affecting {} candidate(s)",
                clones.lsh_buckets_skipped, clones.lsh_candidates_affected
            ),
        ));
    }
    if graph_intel.hotspots_churn_truncated {
        completeness.push_caveat(crate::honesty::HonestyCaveat::coverage_gap(
            crate::honesty::HonestyCategory::CoverageGap,
            None,
            "git churn history window was truncated; hotspot churn counts and scores are a lower bound",
        ));
    }
    if let Some(reason) = delta_basis.and_then(|basis| basis.delta_incomplete.as_deref()) {
        completeness.push_legacy_reason(reason);
    }
    completeness
}

#[cfg(feature = "parse")]
fn preview_completeness(
    broken_callers: &Response<PreviewCaller>,
    parse_status: &str,
    degraded_reason: Option<&str>,
) -> CompositeCompleteness {
    let mut completeness =
        CompositeCompleteness::from_responses([ResponseCompleteness::from(broken_callers)]);
    if let Some(reason) = degraded_reason {
        let category = match parse_status {
            "Failed" | "Partial" | "Fallback" | "Skipped" => {
                crate::honesty::HonestyCategory::ParseFailure
            }
            _ => crate::honesty::HonestyCategory::CoverageGap,
        };
        completeness.push_caveat(crate::honesty::HonestyCaveat::coverage_gap(
            category, None, reason,
        ));
    }
    completeness
}

#[cfg(test)]
#[path = "engine/tests/specifier_tests.rs"]
mod specifier_tests;

#[cfg(test)]
#[path = "engine/tests/span_line_range_tests.rs"]
mod span_line_range_tests;

/// Token cost of one caller line: two paths and a symbol name.
#[cfg(feature = "parse")]
const PREVIEW_CALLER_TOKENS: u32 = 25;

/// Confidence a call edge needs before `preview` will call it a caller.
///
/// The resolver publishes three tiers on this workspace's 50,533 call edges:
/// 1.0 (19,134 edges), 0.9 (4,800) and 0.2 (26,599). The 0.2 tier is
/// name-only attribution, and on a common method name it is not close to
/// right: every `dict.get(...)` in the tree resolves to
/// `LLMCache.get`, giving that one method 921 edges — all of them at 0.2, none
/// of them real. Listing those under "this change breaks" would send a reader
/// to `benchmarks/map_bench.py` to fix a call it does not contain.
///
/// 0.5 sits in the empty band between 0.2 and 0.9, so it separates the tiers
/// rather than cutting through one. Edges below it are counted, not discarded —
/// see `PreviewReport::ambiguous_callers`.
pub const PREVIEW_CALLER_MIN_CONFIDENCE: f32 = 0.5;

/// Describe a parse outcome in one word, for a report a human reads.
#[cfg(feature = "parse")]
fn parse_status_name(outcome: &ParseOutcome) -> &'static str {
    match outcome {
        ParseOutcome::Clean => "clean",
        ParseOutcome::Partial { .. } => "partial",
        ParseOutcome::Fallback { .. } => "fallback",
        ParseOutcome::Failed { .. } => "failed",
        // Not "failed". This word is what a human reads next to the file, and
        // the whole point of the outcome is that nothing went wrong here.
        ParseOutcome::Skipped { .. } => "skipped",
    }
}

/// Options for [`StoreQueryEngine::dead_symbols_with_options`].
#[derive(Debug, Clone, Copy, Default)]
pub struct DeadQueryOptions<'a> {
    pub filter: Option<&'a crate::scope::NameQueryFilter>,
    pub min_confidence: f32,
    pub since: Option<&'a str>,
    pub delta: bool,
}

/// Options for [`StoreQueryEngine::clones_with_options`].
#[derive(Debug, Clone, Copy)]
pub struct CloneQueryOptions<'a> {
    pub kind: Option<devmap_analyze::CloneKind>,
    pub min_nodes: u32,
    pub under: Option<&'a str>,
    pub paths: &'a [String],
    pub include_tests: bool,
    pub cross_file_only: bool,
    pub min_similarity: f32,
    pub min_confidence: f32,
    pub granularity: devmap_analyze::CloneGranularity,
    pub since: Option<&'a str>,
    pub delta: bool,
}

impl Default for CloneQueryOptions<'_> {
    fn default() -> Self {
        Self {
            kind: None,
            min_nodes: 0,
            under: None,
            paths: &[],
            include_tests: false,
            cross_file_only: false,
            min_similarity: devmap_analyze::DEFAULT_NEAR_MIN_SIMILARITY,
            min_confidence: 0.0,
            granularity: devmap_analyze::CloneGranularity::Symbols,
            since: None,
            delta: false,
        }
    }
}

/// Options for [`StoreQueryEngine::diagnostics_with_options`].
#[derive(Debug, Clone, Copy)]
pub struct DiagnosticsOptions<'a> {
    pub paths: &'a [String],
    pub languages: &'a [String],
    pub kinds: &'a [String],
    pub min_confidence: f32,
    pub clone_kind: Option<devmap_analyze::CloneKind>,
    pub min_nodes: u32,
    pub include_tests: bool,
    pub cross_file_only: bool,
    pub min_similarity: f32,
    pub granularity: devmap_analyze::CloneGranularity,
    pub include_churn: bool,
    pub since: Option<&'a str>,
    pub delta: bool,
}

impl Default for DiagnosticsOptions<'_> {
    fn default() -> Self {
        Self {
            paths: &[],
            languages: &[],
            kinds: &[],
            min_confidence: 0.0,
            clone_kind: None,
            min_nodes: 0,
            include_tests: false,
            cross_file_only: false,
            min_similarity: devmap_analyze::DEFAULT_NEAR_MIN_SIMILARITY,
            granularity: devmap_analyze::CloneGranularity::Symbols,
            include_churn: true,
            since: None,
            delta: false,
        }
    }
}

/// Parse a clone kind from a caller-supplied string.
///
/// `None` for an unrecognised name rather than a default, so a caller can
/// reject a typo instead of answering it with an unfiltered report.
pub fn parse_clone_kind(name: &str) -> Option<devmap_analyze::CloneKind> {
    match name {
        "exact" => Some(devmap_analyze::CloneKind::Exact),
        "structural" => Some(devmap_analyze::CloneKind::Structural),
        "near" => Some(devmap_analyze::CloneKind::Near),
        _ => None,
    }
}

/// Parse a clone granularity from a caller-supplied string.
pub fn parse_clone_granularity(name: &str) -> Option<devmap_analyze::CloneGranularity> {
    match name {
        "symbols" => Some(devmap_analyze::CloneGranularity::Symbols),
        "blocks" => Some(devmap_analyze::CloneGranularity::Blocks),
        "all" => Some(devmap_analyze::CloneGranularity::All),
        _ => None,
    }
}

pub fn parse_graph_intel_kind(name: &str) -> Option<GraphIntelKind> {
    match name {
        "god_nodes" => Some(GraphIntelKind::GodNodes),
        "circular_imports" => Some(GraphIntelKind::CircularImports),
        "hotspots" => Some(GraphIntelKind::Hotspots),
        _ => None,
    }
}

/// The repository-relative path a `clones` report is narrowed to, or why the
/// one asked for cannot narrow it.
///
/// The one owner of the rule, so the CLI, the IPC validator and the engine
/// cannot refuse different paths. A leading `./` and a trailing `/` are
/// spelling. Refused: a path naming the whole repository (empty, `.`, `/`),
/// which would keep every group while the caller reads the answer as
/// narrowed; a `..` component, which a repository-relative path never needs;
/// and an absolute path, unless `repo_root` is given and it lies under it, in
/// which case it is the relative path it denotes — the convention
/// `contained_repo_path` follows for the other path-taking commands.
/// Build an [`UnwiredReport`] from an [`devmap_analyze::UnwiredScan`], preserving
/// per-candidate confidence and provenance, enforcing `in_scope` and `cap`, and
/// reporting accurate `shown` / `total` / `truncated` metadata.
fn build_unwired_report(
    unwired_scan: devmap_analyze::UnwiredScan,
    in_scope: impl Fn(&str) -> bool,
    cap: usize,
) -> UnwiredReport {
    let resolved = unwired_scan.resolved_candidates();
    let total = resolved.len();
    let candidates: Vec<devmap_analyze::UnwiredCandidate> = resolved
        .into_iter()
        .filter(|candidate| in_scope(&candidate.path))
        .take(cap)
        .collect();
    let shown = candidates.len();
    let paths: Vec<String> = candidates
        .iter()
        .map(|candidate| candidate.path.clone())
        .collect();
    let truncated = total > shown;
    UnwiredReport {
        paths,
        candidates,
        shown,
        total,
        truncated,
        excluded_coverage_loss: unwired_scan.excluded_coverage_loss,
        excluded_import_blind: unwired_scan.excluded_import_blind,
        excluded_not_code: unwired_scan.excluded_not_code,
        excluded_exempt: unwired_scan.excluded_exempt,
        incomplete_reason: None,
    }
}

/// Normalize a list of repository-relative (or repo-contained absolute) scope
/// paths for `diagnostics`. Rejects path traversal (`..`) and out-of-repo
/// absolute paths, deduplicates and sorts the result, and allows paths that are
/// absent from the index (e.g. deleted or non-code files in a git diff).
fn normalize_diagnostic_scopes(
    paths: &[String],
    repo_root: Option<&str>,
) -> anyhow::Result<Vec<String>> {
    let mut normalized = Vec::with_capacity(paths.len());
    for raw in paths {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let scope = clone_path_scope(trimmed, repo_root)
            .map_err(|message| anyhow::Error::new(InvalidParameter { message }))?;
        normalized.push(scope);
    }
    normalized.sort();
    normalized.dedup();
    Ok(normalized)
}

pub fn clone_path_scope(raw: &str, repo_root: Option<&str>) -> Result<String, String> {
    let whole = || {
        format!(
            "clone path {raw:?} names the whole repository; omit it to see every group, or name a \
             repository-relative file or directory"
        )
    };
    let normalized = crate::path_norm::normalize_lexical_path(raw);
    if normalized.is_empty() {
        return Err(whole());
    }
    if crate::path_norm::has_parent_dir(&normalized) {
        return Err(format!(
            "clone path {raw:?} has a `..` component; name a repository-relative file or \
             directory without one"
        ));
    }
    if crate::path_norm::is_rooted_or_absolute(&normalized) {
        let Some(root) = repo_root else {
            return Err(format!(
                "clone path {raw:?} is absolute, and this index records no repository root to \
                 place it under; name a repository-relative file or directory"
            ));
        };
        return match crate::path_norm::strip_repo_root(&normalized, root) {
            Some(rest) if rest.is_empty() => Err(whole()),
            Some(rest) => Ok(rest),
            None => Err(format!(
                "clone path {raw:?} is absolute and outside the indexed repository ({root})"
            )),
        };
    }
    Ok(normalized)
}

/// Token cost of one clone group: a header line plus one line per member.
///
/// Public because a caller that filters groups has to re-take the budget over
/// what survives, and it must charge the same rate this engine did — two copies
/// of the arithmetic is how a response comes to report a token count it did not
/// spend.
pub fn clone_group_tokens(group: &devmap_analyze::CloneGroup) -> u32 {
    /// A group's header line.
    const HEADER_TOKENS: u32 = 12;
    /// One member line: a path, a symbol name, and a span.
    const MEMBER_TOKENS: u32 = 25;
    HEADER_TOKENS + group.members.len() as u32 * MEMBER_TOKENS
}

pub fn oversized_symbol_tokens(sym: &devmap_analyze::OversizedSymbol) -> u32 {
    const BASE_TOKENS: u32 = 28;
    BASE_TOKENS + sym.reasons.len() as u32 * 6
}

pub fn god_file_tokens(file: &devmap_analyze::GodFile) -> u32 {
    const BASE_TOKENS: u32 = 30;
    BASE_TOKENS + file.reasons.len() as u32 * 6
}

pub fn god_node_tokens(_node: &devmap_analyze::GodNode) -> u32 {
    24
}

pub fn import_cycle_tokens(cycle: &devmap_analyze::ImportCycle) -> u32 {
    10 + cycle.nodes.len() as u32 * 8
}

pub fn hotspot_tokens(_hotspot: &devmap_analyze::Hotspot) -> u32 {
    24
}

fn edge_node_matches(file: &str, symbol: &str, query: &str) -> bool {
    crate::query_match::traversal_start_matches(query, symbol, file)
}

/// Stable name of an edge kind, for tie-breaking.
///
/// The comparator used `format!("{:?}", kind)`, which allocated two `String`s
/// per comparison inside a sort over every edge in the generation. These are
/// the same names `Debug` derives, so the ordering is unchanged and no
/// allocation happens.
fn edge_kind_name(kind: EdgeKind) -> &'static str {
    match kind {
        EdgeKind::Imports => "Imports",
        EdgeKind::Calls => "Calls",
        EdgeKind::Contains => "Contains",
        EdgeKind::Defines => "Defines",
        EdgeKind::Instantiates => "Instantiates",
        EdgeKind::Extends => "Extends",
        EdgeKind::Implements => "Implements",
        EdgeKind::SubscribesTo => "SubscribesTo",
        EdgeKind::HandlesRoute => "HandlesRoute",
        EdgeKind::Registers => "Registers",
        EdgeKind::WiredTo => "WiredTo",
        EdgeKind::MemberOf => "MemberOf",
        EdgeKind::DependsOn => "DependsOn",
        EdgeKind::TaintFlow => "TaintFlow",
        EdgeKind::References => "References",
    }
}

/// A caller-supplied path that does not resolve inside the indexed repository.
///
/// A distinct type rather than a bare `anyhow!` so the IPC layer can answer it
/// as a rejected *parameter* instead of an internal failure: the caller asked
/// for something it is not allowed to ask for, and "the request was invalid" is
/// a different fact from "the query broke".
#[derive(Debug)]
pub struct PathOutsideRepoRoot {
    /// The path exactly as the caller supplied it.
    pub requested: String,
    /// Why it was refused.
    pub reason: String,
}

impl std::fmt::Display for PathOutsideRepoRoot {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{:?} {}", self.requested, self.reason)
    }
}

impl std::error::Error for PathOutsideRepoRoot {}

/// A parameter value the engine refused after reading the index: a transport
/// reports it as a rejected parameter, as it does [`PathOutsideRepoRoot`],
/// not as a query that broke. For the checks only the index can make — a
/// `clones` path no indexed file is under — which a request validator
/// cannot run before the store is open.
#[derive(Debug)]
pub struct InvalidParameter {
    pub message: String,
}

impl std::fmt::Display for InvalidParameter {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for InvalidParameter {}

/// Resolve a caller-supplied path against the indexed repository root, or
/// refuse it.
///
/// `preview` is the one query that reads a file the *caller* names, and the
/// name arrives over IPC from any process that can reach the socket. Joined
/// onto the root unchecked, `../../etc/passwd` reads outside the repository;
/// used verbatim when absolute, any path at all does. What came back was not a
/// diff but a listing of every symbol and signature in the target file.
///
/// The rule is `daemon.rs::collect_pending_path`'s, which already guards
/// watcher paths, applied to the same question:
///
/// 1. A `..` component is refused outright — a repository-relative path never
///    needs one, and normalising it away would silently accept the escape.
/// 2. An absolute path is accepted only when it lies under the root, and is
///    then treated as the relative path it denotes. This is the daemon's own
///    convention for watcher paths, so refusing it outright would split the
///    two surfaces.
/// 3. The resolved candidate must be lexically under the root, and — when it
///    exists — its *canonical* form must be too, which is what catches a
///    symlink whose every component sits inside the repository.
///
/// With no recorded root (a pre-v7 generation, or an in-memory store) there is
/// nothing to contain against, so an absolute path cannot be shown to be
/// inside the repository and is refused. A relative path is resolved against
/// the process's working directory exactly as before, which rule 1 keeps from
/// climbing out of it.
#[cfg(feature = "parse")]
pub(crate) struct ContainedRepoPath {
    #[allow(dead_code)]
    pub(crate) disk_path: PathBuf,
    pub(crate) repo_relative: String,
}

#[cfg(feature = "parse")]
pub(crate) fn contained_repo_path(
    repo_root: Option<&str>,
    path: &str,
) -> Result<ContainedRepoPath, PathOutsideRepoRoot> {
    let refuse = |reason: &str| PathOutsideRepoRoot {
        requested: path.to_string(),
        reason: reason.to_string(),
    };
    if path.trim().is_empty() {
        return Err(refuse("is empty"));
    }
    let normalized = crate::path_norm::normalize_lexical_path(path);
    if normalized.is_empty() {
        return Err(refuse("is empty"));
    }
    if crate::path_norm::has_parent_dir(&normalized)
        || Path::new(path)
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return Err(refuse("contains a parent traversal component"));
    }

    let is_abs =
        crate::path_norm::is_rooted_or_absolute(&normalized) || Path::new(path).is_absolute();
    let Some(root) = repo_root else {
        if is_abs {
            return Err(refuse(
                "is absolute, and this generation records no repository root to \
                 contain it within",
            ));
        }
        return Ok(ContainedRepoPath {
            disk_path: PathBuf::from(&normalized),
            repo_relative: normalized,
        });
    };
    let root_path = Path::new(root);

    let repo_relative = if is_abs {
        match crate::path_norm::strip_repo_root(&normalized, root) {
            Some(rel) if !rel.is_empty() => rel,
            Some(_) => return Err(refuse("names the repository root rather than a file")),
            None => return Err(refuse("is outside the indexed repository root")),
        }
    } else {
        normalized
    };

    let candidate = root_path.join(&repo_relative);
    if !candidate.starts_with(root_path) {
        return Err(refuse("is outside the indexed repository root"));
    }

    // Only a path that exists can be canonicalized, and a preview of a file
    // that does not exist yet is a legitimate request — it is how a new file is
    // previewed. Rules 1 and 3 already bound where a non-existent path could
    // point.
    if candidate.exists() {
        let canonical_root = root_path
            .canonicalize()
            .unwrap_or_else(|_| root_path.to_path_buf());
        match candidate.canonicalize() {
            Ok(canonical) if !canonical.starts_with(&canonical_root) => {
                return Err(refuse("resolves outside the indexed repository root"));
            }
            Ok(_) => {}
            Err(_) => return Err(refuse("could not be resolved for containment checking")),
        }
    }
    Ok(ContainedRepoPath {
        disk_path: candidate,
        repo_relative,
    })
}

pub fn resolved_edge_from_stored(edge: StoredEdge) -> anyhow::Result<ResolvedEdge> {
    stored_edge_to_resolved(edge)
}

/// The latest generation's graph core — nodes, edges and route nodes — read
/// from the store, for the views that walk the whole graph: `routes`,
/// `shape-check`, `api-impact` and `cypher`.
///
/// The artifact's `nodes` and `edges` and none of its panels — no `git log`,
/// no intel, no dead-code list, no freshness; `build_graph_core_value` says
/// what building the whole artifact cost these views. One owner, so the CLI
/// and the MCP server answer those questions from the same graph. Every edge
/// is read (`min_confidence` 0): the views report each edge's own confidence
/// rather than pre-filtering it away.
pub fn graph_core_for_store(store: &Store) -> anyhow::Result<serde_json::Value> {
    graph_core_for_store_cancellable(store, &Cancel::new())
}

/// [`graph_core_for_store`], stopped when `cancel` is tripped.
///
/// Every read here is the whole generation — every extraction payload decoded,
/// every edge converted — so a caller that has stopped waiting is consulted
/// before each read, between decoded rows, and through the edge conversion,
/// rather than after all of it.
pub fn graph_core_for_store_cancellable(
    store: &Store,
    cancel: &Cancel,
) -> anyhow::Result<serde_json::Value> {
    cancel.check()?;
    store
        .latest_generation_id()?
        .ok_or_else(|| anyhow::anyhow!("no committed generation: run `devmap build` first"))?;
    let extractions = latest_extractions_cancellable(store, cancel)?;
    cancel.check()?;
    let analysis = store
        .latest_analysis()?
        .ok_or_else(|| anyhow::anyhow!("no committed generation: run `devmap build` first"))?;
    cancel.check()?;
    let edges = store
        .latest_edges(0.0)?
        .into_iter()
        .enumerate()
        .map(|(index, edge)| {
            cancel.check_every(index + 1)?;
            resolved_edge_from_stored(edge)
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    cancel.check()?;
    let repo_root = store.latest_repo_root()?;
    Ok(crate::build_graph_core_value(
        &extractions,
        &analysis,
        &edges,
        repo_root.as_deref(),
    ))
}

/// The stacked lane's graph core — base extractions and edges merged with the
/// worktree's delta overlay, rooted at [`StackedStore::worktree_root`].
pub fn graph_core_for_stacked(stacked: &crate::StackedStore) -> anyhow::Result<serde_json::Value> {
    graph_core_for_stacked_cancellable(stacked, &Cancel::new())
}

/// [`graph_core_for_stacked`], stopped when `cancel` is tripped.
///
/// Strictly read-only: never writes to `delta.sqlite` or the donor base store.
pub fn graph_core_for_stacked_cancellable(
    stacked: &crate::StackedStore,
    cancel: &Cancel,
) -> anyhow::Result<serde_json::Value> {
    cancel.check()?;
    let base = stacked.base_store();
    base.latest_generation_id()?
        .ok_or_else(|| anyhow::anyhow!("no committed generation: run `devmap build` first"))?;
    let base_extractions = latest_extractions_cancellable(base, cancel)?;
    cancel.check()?;
    let overlay = stacked.overlay();
    let mut extractions =
        Vec::with_capacity(base_extractions.len() + overlay.added_extractions.len());
    for (index, ext) in base_extractions.into_iter().enumerate() {
        cancel.check_every(index + 1)?;
        let path = std::path::Path::new(&ext.file_path);
        if overlay.is_file_tombstoned(path)
            || overlay.modified_files.contains_key(path)
            || overlay.added_extractions.contains_key(&ext.file_path)
        {
            continue;
        }
        extractions.push(ext);
    }
    for (index, (path, ext)) in overlay.added_extractions.iter().enumerate() {
        cancel.check_every(index + 1)?;
        if overlay.is_file_tombstoned(std::path::Path::new(path)) {
            continue;
        }
        extractions.push(ext.clone());
    }
    cancel.check()?;
    let analysis = base
        .latest_analysis()?
        .ok_or_else(|| anyhow::anyhow!("no committed generation: run `devmap build` first"))?;
    cancel.check()?;
    let edges = match stacked.generation_edges_with_id(cancel)? {
        Some((_, index)) => (0..index.len() as u32)
            .enumerate()
            .map(|(i, id)| {
                cancel.check_every(i + 1)?;
                resolved_edge_from_stored(index.stored_edge(id))
            })
            .collect::<anyhow::Result<Vec<_>>>()?,
        None => Vec::new(),
    };
    cancel.check()?;
    let repo_root = stacked.worktree_root().to_string_lossy();
    Ok(crate::build_graph_core_value(
        &extractions,
        &analysis,
        &edges,
        Some(repo_root.as_ref()),
    ))
}

/// Every extraction of the latest generation, abandoned between rows once
/// `cancel` is tripped. The decode holds the store's connection, so stopping
/// between rows is what hands it back to the next query.
fn latest_extractions_cancellable(
    store: &Store,
    cancel: &Cancel,
) -> anyhow::Result<Vec<Extraction>> {
    store
        .latest_extractions_until(&mut || cancel.check().is_err())?
        .ok_or_else(|| anyhow::Error::new(crate::cancel::QueryCancelled))
}

fn stored_edge_to_resolved(edge: StoredEdge) -> anyhow::Result<ResolvedEdge> {
    // The kind table lives with the rows it decodes, in `devmap-store`: the
    // stored spelling is that crate's `format!("{kind:?}")` on the way in, and
    // a second table here could disagree with the one the edge index uses.
    let edge_kind = devmap_store::edge_kind_from_stored(&edge.edge_kind)?;
    // The evidence tier the row carries, decoded by the same owner the edge
    // index uses. A row written before the column existed comes back as a
    // reconstruction and says so; nothing here rounds it up to a reading.
    let evidence = devmap_store::edge_resolution(&edge)?;
    Ok(ResolvedEdge {
        source_file: edge.source_file,
        target_file: edge.target_file,
        source_symbol: edge.source_symbol,
        target_symbol: edge.target_symbol,
        edge_kind,
        confidence: Confidence(edge.confidence),
        // The payload is not persisted — an `ImportScoped` row does not carry
        // `imported_from` — so the variant is not rebuilt: a `Resolution`
        // invented to fill it would be a guess wearing the resolver's type.
        // The kind and its provenance travel in `evidence` instead.
        resolution: None,
        evidence: Some(evidence),
        details: None,
        access_mode: None,
    })
}

/// Compute the `walk_incomplete` reason for a file's skeleton from its
/// persisted [`Extraction`].
///
/// Returns `Some` whenever `parse_outcome.may_have_lost_declarations()` is
/// true (`Partial` with named nonzero-width error regions, `Failed`,
/// `Fallback`, or `Skipped`) or `decl_gaps` is non-empty, and `None`
/// otherwise so cleanly parsed files omit `walk_incomplete` from JSON.
pub(crate) fn skeleton_walk_incomplete(extraction: &Extraction) -> Option<String> {
    declarations_incomplete(&extraction.parse_outcome, extraction.decl_gaps.len())
}

/// [`skeleton_walk_incomplete`] from the two facts it is decided on.
pub(crate) fn declarations_incomplete(
    parse_outcome: &ParseOutcome,
    decl_gaps: usize,
) -> Option<String> {
    let parse_reason = if parse_outcome.may_have_lost_declarations() {
        match parse_outcome {
            ParseOutcome::Clean => None,
            ParseOutcome::Partial {
                error_ranges,
                nameless_ranges,
            } => {
                let named_errors = error_ranges
                    .iter()
                    .filter(|range| {
                        range.end_byte > range.start_byte && !nameless_ranges.contains(range)
                    })
                    .count();
                Some(format!(
                    "partial parse ({named_errors} error region(s)); declarations inside error regions may be missing"
                ))
            }
            ParseOutcome::Failed { reason } => {
                let detail = reason.trim();
                if detail.is_empty() {
                    Some("parse failed; declarations could not be extracted".to_string())
                } else {
                    Some(format!(
                        "parse failed ({detail}); declarations could not be extracted"
                    ))
                }
            }
            ParseOutcome::Fallback { reason } => {
                let detail = reason.trim();
                if detail.is_empty() {
                    Some("fallback extraction; declarations may be incomplete".to_string())
                } else {
                    Some(format!(
                        "fallback extraction ({detail}); declarations may be incomplete"
                    ))
                }
            }
            ParseOutcome::Skipped { reason } => {
                let detail = reason.trim();
                if detail.is_empty() {
                    Some("parse skipped; declarations were not extracted".to_string())
                } else {
                    Some(format!(
                        "parse skipped ({detail}); declarations were not extracted"
                    ))
                }
            }
        }
    } else {
        None
    };

    let gap_reason = (decl_gaps != 0)
        .then(|| format!("{decl_gaps} declaration gap(s); some declarations may be missing"));

    devmap_analyze::combine_reasons(parse_reason, gap_reason)
}

/// What a keyword read found.
enum KeywordRead {
    Page(Box<devmap_store::SearchPage>),
    /// The store holds no generation.
    NoGeneration,
    /// A generation was pinned and was pruned before its page was read.
    Pruned(u32),
}

impl KeywordRead {
    fn from_page(page: Option<devmap_store::SearchPage>) -> Self {
        page.map_or(Self::NoGeneration, |page| Self::Page(Box::new(page)))
    }

    /// The page, or why there is none. A pruned generation is not an empty or
    /// unbuilt store: the index is there and a retry reads its newer generation.
    fn into_page(self) -> Result<devmap_store::SearchPage, String> {
        match self {
            Self::Page(page) => Ok(*page),
            Self::NoGeneration => Err("no persisted generation is available".to_string()),
            Self::Pruned(generation) => Err(format!(
                "generation {generation}, the one this query was reading, was pruned while the \
                 query ran — the index is not empty or unbuilt; retry the query"
            )),
        }
    }
}

/// Returns whether a repository-relative path returned by `dc-grep::ranked_search`
/// satisfies the caller's `--path` and `--language` `SymbolScope` filters.
fn lexical_path_in_scope(
    path: &str,
    symbol_scope: Option<&crate::scope::SymbolScope>,
    resolved: Option<&crate::scope::ResolvedScope>,
) -> bool {
    let (Some(sym_scope), Some(res)) = (symbol_scope, resolved) else {
        return true;
    };
    if res.contains(path) {
        return true;
    }
    // When `--language` is set, only files indexed with a matching language in
    // `devmap.sqlite` (tracked in `res`) satisfy the language constraint.
    if !sym_scope.languages().is_empty() {
        return false;
    }
    // When only `--path` prefixes are set, admit unindexed text/config files
    // (e.g. `clouds.yaml`, `.mvn/...`) under any normalized scope prefix.
    res.report.paths.iter().any(|prefix| {
        path == prefix
            || path
                .strip_prefix(prefix.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

/// Build a file-level `StoredSymbol` for a non-indexed text/config file
/// surfaced by `dc-grep::ranked_search` (e.g. `clouds.yaml` or `.mvn/...`).
///
/// Uses `safe_fs::read_repo_source` and `devmap_extract::source_identity` so
/// path confinement, size ceilings, secret-file withholding, and hash
/// verification in `hit_from_stored` remain intact.
fn synthetic_file_symbol(path: &str, repo_root: Option<&str>) -> Option<StoredSymbol> {
    let source = devmap_extract::safe_fs::read_repo_source(
        repo_root.map(Path::new),
        path,
        devmap_extract::MAX_SOURCE_BYTES,
    )
    .ok()?;
    let content_hash = devmap_extract::source_identity(&source);
    let name = Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path)
        .to_string();
    Some(StoredSymbol {
        name,
        qualified_name: path.to_string(),
        kind: "file".to_string(),
        path: path.to_string(),
        span_start: 0,
        span_end: source.len(),
        is_exported: true,
        content_hash,
    })
}

#[cfg(test)]
#[path = "engine/tests/attribution_disclosure_tests.rs"]
mod attribution_disclosure_tests;

#[cfg(test)]
#[cfg(feature = "parse")]
mod conflict_and_merge_queue_verdict_tests {
    use super::StoreQueryEngine;
    use crate::merge_queue::MergeQueuePlanOptions;
    use crate::model::IndexState;
    use devmap_store::Store;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn engine_exit_preserves_degraded_and_stale_for_conflicts_and_merge_queue() {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("devmap-engine-verdict-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let anchor = root.join("repo");
        std::fs::create_dir_all(anchor.join("src")).unwrap();
        std::fs::write(anchor.join("src/lib.rs"), "pub fn a() -> i32 { 1 }\n").unwrap();

        let run_git = |args: &[&str]| {
            let status = Command::new("git")
                .args(args)
                .current_dir(&anchor)
                .env("GIT_AUTHOR_NAME", "test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .status()
                .expect("run git");
            assert!(status.success(), "git {args:?} failed");
        };

        run_git(&["init", "-b", "main"]);
        run_git(&["add", "."]);
        run_git(&["commit", "-m", "init"]);
        let head_sha = String::from_utf8(
            Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(&anchor)
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap()
        .trim()
        .to_string();

        let db = anchor.join(".devmap").join("devmap.sqlite");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let store = Store::open(&db).unwrap();
        store
            .bind_repo_root(&anchor.canonicalize().unwrap())
            .unwrap();
        let exts = vec![devmap_extract::extract_file(
            "src/lib.rs",
            &std::fs::read_to_string(anchor.join("src/lib.rs")).unwrap(),
        )];
        let mut resolver = devmap_resolve::Resolver::new();
        resolver.index_extractions(&exts);
        let res = resolver.resolve_all(&exts).unwrap();
        let analysis = devmap_analyze::analyze(&exts, &res);
        store
            .save_generation_with_metadata(
                &exts,
                &res,
                &analysis,
                devmap_store::GenerationWriteOpts::default(),
                &head_sha,
            )
            .unwrap();
        let _ = store.write_latest_csr_sidecar().unwrap();
        // Record a fresh source-freshness verdict so StoreQueryEngine::exit would
        // normally pass IndexState::Ready to apply_health.
        let _ = store.status("test").unwrap();
        drop(store);

        // 1. Advance HEAD without editing tracked files -> working tree looks fresh,
        //    so exit() passes Ready, but apply_health must preserve Stale.
        run_git(&["commit", "--allow-empty", "-m", "head moved"]);
        let store = Store::open(&db).unwrap();
        let engine = StoreQueryEngine::new(&store);

        let sc_stale = engine
            .semantic_conflicts(&anchor, "main", "HEAD", None, 16)
            .unwrap();
        assert_eq!(sc_stale.index_state, IndexState::Stale);
        assert!(!sc_stale.verified);
        assert!(sc_stale.recovery_action.is_some());

        let mq_stale = engine
            .merge_queue_plan(
                &anchor,
                &["main".to_string()],
                &MergeQueuePlanOptions::default(),
            )
            .unwrap();
        assert_eq!(mq_stale.index_state, IndexState::Stale);
        assert!(!mq_stale.verified);
        assert!(mq_stale.recovery_action.is_some());
        drop(engine);
        drop(store);

        // 2. Remove CSR sidecar and break edge materialization on a fresh built store ->
        //    exit() passes Ready, and apply_health must preserve Degraded.
        let store = Store::open_read_only(&db).unwrap();
        let _ = std::fs::remove_file(Store::csr_sidecar_path(&db));
        let raw = rusqlite::Connection::open(&db).unwrap();
        raw.execute("DELETE FROM generation_edge_snapshots", [])
            .unwrap();
        raw.execute("DROP VIEW generation_edges", []).unwrap();
        drop(raw);
        let engine = StoreQueryEngine::new(&store);

        let sc_degraded = engine
            .semantic_conflicts(&anchor, "main", "HEAD", Some("main"), 16)
            .unwrap();
        assert_eq!(sc_degraded.index_state, IndexState::Degraded);
        assert!(!sc_degraded.verified);
        assert!(sc_degraded.recovery_action.is_some());

        let mq_degraded = engine
            .merge_queue_plan(
                &anchor,
                &["main".to_string()],
                &MergeQueuePlanOptions {
                    base_ref: Some("main".to_string()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(mq_degraded.index_state, IndexState::Degraded);
        assert!(!mq_degraded.verified);
        assert!(mq_degraded.recovery_action.is_some());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn engine_exit_reports_degraded_for_damaged_fts_obsolete_extraction_and_resolver_mismatch() {
        use crate::model::Request;

        static NEXT: AtomicU64 = AtomicU64::new(1);
        let make_built_store = |label: &str| {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "devmap-engine-health-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&root);
            let repo = root.join("repo");
            std::fs::create_dir_all(repo.join("src")).unwrap();
            std::fs::write(repo.join("src/lib.rs"), "pub fn alpha() -> i32 { 1 }\n").unwrap();
            let db = repo.join(".devmap").join("devmap.sqlite");
            std::fs::create_dir_all(db.parent().unwrap()).unwrap();
            let store = Store::open(&db).unwrap();
            store.bind_repo_root(&repo.canonicalize().unwrap()).unwrap();
            let exts = vec![devmap_extract::extract_file(
                "src/lib.rs",
                &std::fs::read_to_string(repo.join("src/lib.rs")).unwrap(),
            )];
            let mut resolver = devmap_resolve::Resolver::new();
            resolver.index_extractions(&exts);
            let res = resolver.resolve_all(&exts).unwrap();
            let analysis = devmap_analyze::analyze(&exts, &res);
            store.save_generation(&exts, &res, &analysis).unwrap();
            let _ = store.status("test").unwrap();
            (root, repo, db, store)
        };

        let req = || Request {
            query: "alpha".to_string(),
            token_budget: 2000,
            min_confidence: 0.0,
            max_depth: 1,
        };

        // 1. Unbuilt store preserves IndexState::Unbuilt.
        let unbuilt = Store::open_in_memory().unwrap();
        let unbuilt_ans = StoreQueryEngine::new(&unbuilt).search(req()).unwrap();
        assert_eq!(unbuilt_ans.index_state, IndexState::Unbuilt);
        assert!(unbuilt_ans.recovery_action.is_some());

        // 2. Healthy fresh store reports Ready with no recovery_action and caches the health probe.
        let (root_ok, repo_ok, db_ok, store_ok) = make_built_store("healthy");
        let engine_ok = StoreQueryEngine::new(&store_ok);
        let first = engine_ok.search(req()).unwrap();
        assert_eq!(first.index_state, IndexState::Ready);
        assert!(first.recovery_action.is_none());
        let probes_after_first = store_ok.store_health_probe_calls();
        assert_eq!(probes_after_first, 1);

        let second = engine_ok.search(req()).unwrap();
        assert_eq!(second.index_state, IndexState::Ready);
        assert!(second.recovery_action.is_none());
        assert_eq!(
            store_ok.store_health_probe_calls(),
            probes_after_first,
            "repeated healthy queries against the same generation must reuse cached health verdict"
        );

        // Stale working tree on a healthy store preserves IndexState::Stale.
        std::fs::write(repo_ok.join("src/lib.rs"), "pub fn alpha() -> i32 { 2 }\n").unwrap();
        let _ = store_ok.status("test").unwrap();
        let stale = engine_ok.search(req()).unwrap();
        assert_eq!(stale.index_state, IndexState::Stale);
        assert!(stale.recovery_action.is_some());
        drop(engine_ok);
        drop(store_ok);
        let _ = std::fs::remove_dir_all(&root_ok);

        // 3. Damaged FTS search index reports IndexState::Degraded with recovery_action.
        let (root_fts, _repo_fts, db_fts, store_fts) = make_built_store("fts");
        let raw = rusqlite::Connection::open(&db_fts).unwrap();
        raw.execute("DELETE FROM nodes_fts", []).unwrap();
        drop(raw);
        let fts_ans = StoreQueryEngine::new(&store_fts).impact(req()).unwrap();
        assert_eq!(
            fts_ans.index_state,
            IndexState::Degraded,
            "damaged FTS index must report Degraded, not Ready"
        );
        assert!(fts_ans.recovery_action.is_some());
        drop(store_fts);
        let _ = std::fs::remove_dir_all(&root_fts);

        // 4. Obsolete extraction payload reports IndexState::Degraded with recovery_action.
        let (root_ext, _repo_ext, db_ext, store_ext) = make_built_store("obsolete-ext");
        let raw = rusqlite::Connection::open(&db_ext).unwrap();
        raw.execute(
            "UPDATE file_payloads SET grammar_version = 'obsolete-0'",
            [],
        )
        .unwrap();
        drop(raw);
        let ext_ans = StoreQueryEngine::new(&store_ext).search(req()).unwrap();
        assert_eq!(
            ext_ans.index_state,
            IndexState::Degraded,
            "obsolete extraction payload must report Degraded, not Ready"
        );
        assert!(ext_ans.recovery_action.is_some());
        drop(store_ext);
        let _ = std::fs::remove_dir_all(&root_ext);

        // 5. Resolver stamp mismatch reports IndexState::Degraded with recovery_action.
        let (root_res, _repo_res, db_res, store_res) = make_built_store("resolver-mismatch");
        let raw = rusqlite::Connection::open(&db_res).unwrap();
        raw.execute(
            "UPDATE generations SET analysis_json = json_set(analysis_json, '$.resolver_epoch', '0')",
            [],
        )
        .unwrap();
        drop(raw);
        let res_ans = StoreQueryEngine::new(&store_res).search(req()).unwrap();
        assert_eq!(
            res_ans.index_state,
            IndexState::Degraded,
            "resolver stamp mismatch must report Degraded, not Ready"
        );
        assert!(res_ans.recovery_action.is_some());
        drop(store_res);
        let _ = std::fs::remove_dir_all(&root_res);

        let _ = db_ok;
    }

    #[test]
    fn build_unwired_report_preserves_candidates_and_sets_truncation() {
        let scan = devmap_analyze::UnwiredScan {
            paths: vec![
                "src/a.py".to_string(),
                "src/b.py".to_string(),
                "src/c.py".to_string(),
            ],
            candidates: vec![
                devmap_analyze::UnwiredCandidate {
                    path: "src/a.py".to_string(),
                    confidence: 0.90,
                    reason: devmap_analyze::UnwiredReason::DirectZeroInbound,
                },
                devmap_analyze::UnwiredCandidate {
                    path: "src/b.py".to_string(),
                    confidence: 0.75,
                    reason: devmap_analyze::UnwiredReason::PeeledDeadChain,
                },
                devmap_analyze::UnwiredCandidate {
                    path: "src/c.py".to_string(),
                    confidence: 0.60,
                    reason: devmap_analyze::UnwiredReason::IsolatedImportCycle,
                },
            ],
            ..Default::default()
        };

        // Capped report sets truncated = true and preserves per-row confidence & reason.
        let capped = super::build_unwired_report(scan.clone(), |_| true, 2);
        assert_eq!(capped.total, 3);
        assert_eq!(capped.shown, 2);
        assert!(capped.truncated);
        assert_eq!(capped.paths, vec!["src/a.py", "src/b.py"]);
        assert_eq!(capped.candidates.len(), 2);
        assert_eq!(capped.candidates[0].confidence, 0.90);
        assert_eq!(
            capped.candidates[0].reason,
            devmap_analyze::UnwiredReason::DirectZeroInbound
        );
        assert_eq!(capped.candidates[1].confidence, 0.75);
        assert_eq!(
            capped.candidates[1].reason,
            devmap_analyze::UnwiredReason::PeeledDeadChain
        );

        // Uncapped full report sets truncated = false.
        let full = super::build_unwired_report(scan, |_| true, 10);
        assert_eq!(full.total, 3);
        assert_eq!(full.shown, 3);
        assert!(!full.truncated);
        assert_eq!(full.candidates.len(), 3);

        // Empty scan emits empty candidates and truncated = false.
        let empty =
            super::build_unwired_report(devmap_analyze::UnwiredScan::default(), |_| true, 10);
        assert_eq!(empty.total, 0);
        assert_eq!(empty.shown, 0);
        assert!(!empty.truncated);
        assert!(empty.candidates.is_empty());
        assert!(empty.paths.is_empty());
    }
}

#[cfg(all(test, feature = "parse"))]
#[path = "engine/tests/pruned_generation_namesake.rs"]
mod pruned_generation_namesake;

#[cfg(all(test, feature = "parse"))]
#[path = "engine/tests/pruned_keyword_page.rs"]
mod pruned_keyword_page;

#[cfg(all(test, feature = "parse"))]
#[path = "engine/tests/pruned_savings.rs"]
mod pruned_savings;

#[cfg(all(test, feature = "parse"))]
#[path = "engine/tests/charged_scope_pairing.rs"]
mod charged_scope_pairing;

#[cfg(test)]
#[path = "engine/tests/radius_key_bounds.rs"]
mod radius_key_bounds;

#[cfg(all(test, feature = "parse"))]
#[path = "engine/tests/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "engine/tests/indexed_start_equivalence_tests.rs"]
mod indexed_start_equivalence_tests;

// Needs the parsing frontend: every case here builds a real generation from
// source. Without `parse` the crate answers questions about a persisted map and
// cannot make one, so these are compiled out rather than left to break the
// `--no-default-features` build.
#[cfg(all(test, feature = "parse"))]
#[path = "engine/tests/search_bounds_tests.rs"]
mod search_bounds_tests;

#[cfg(all(test, feature = "parse"))]
#[path = "engine/tests/composition_cancellation_tests.rs"]
mod composition_cancellation_tests;

#[cfg(all(test, feature = "parse"))]
#[path = "engine/tests/corpus_read_cancellation_tests.rs"]
mod corpus_read_cancellation_tests;
