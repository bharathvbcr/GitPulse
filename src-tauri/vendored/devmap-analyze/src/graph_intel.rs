//! Graph intelligence: the hubs a repository leans on, and its import cycles.
//!
//! This is the port of `src/devcouncil/indexing/graph/intel.py`'s
//! `god_nodes` and `circular_imports`, which reached `code_graph.json`'s
//! `meta` through `enrich_graph_intel`. That function lost both of its call
//! sites in `d232dea` when the Python graph builder was retired, and nothing
//! has called it since — so the two panels `viz.py:520-522` renders from those
//! keys have shown `(none)` on every graph written after the cutover,
//! regardless of what the repository contains.
//!
//! Recomputing them here rather than reviving the Python is the same decision
//! `d232dea` made: the kernel already holds the edges, and a second producer
//! of an artifact the kernel owns is exactly what that commit removed.
//!
//! `hotspots` is here too, and its shape is the reason it arrived late: it is
//! churn × coupling — `git log --since=90.days --name-only` scored against
//! fan-in — and the churn half is repository *history*, which this crate does
//! not and should not read. So the reading is `devmap-query`'s
//! (`inventory::churn`, one bounded subprocess) and the scoring is here, which
//! keeps this crate a pure function of what it is handed and puts one owner on
//! each half. Handing this function an empty churn map is not the same as
//! handing it none: the caller carries the reason and emits it, so an empty
//! `hotspots` from a repository with no history is never the same answer as an
//! empty one from a repository whose files nothing has touched.

use crate::arch::{
    analyze_architecture, is_excluded_cycle_path, SubsystemCycle, DEFAULT_SUBSYSTEM_MIN_CONFIDENCE,
    SUBSYSTEM_CYCLE_CAP,
};
use crate::bloat::SymbolSizeRecord;
use crate::dead_clusters::strongly_connected_components;
use std::collections::{BTreeMap, BTreeSet};

use devmap_extract::model::EdgeKind;
use devmap_resolve::model::ResolvedEdge;

/// Most ranked hubs to emit. The Python writer used 15 and `viz.py` slices to
/// 30; the smaller of the two is the one that ever bound the output.
pub const GOD_NODE_CAP: usize = 15;

/// Most import cycles to emit. `circular_imports` used 50 and `viz.py` slices
/// to 30, so 30 is what a reader could ever see.
pub const IMPORT_CYCLE_CAP: usize = 30;

/// Most hotspots to emit. The Python original's `top_n = 20`; `viz.py` slices
/// to 30, so 20 is the bound that ever bit.
pub const HOTSPOT_CAP: usize = 20;

/// Per-section caps applied when emitting a [`GraphIntel`] report.
///
/// Static `code_graph.json` exports use [`Self::CODE_GRAPH`]; interactive
/// queries use [`Self::UNCAPPED`] so path filtering and token budgeting operate
/// over the full ranked population.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GraphIntelCaps {
    pub god_nodes: usize,
    pub circular_imports: usize,
    pub hotspots: usize,
}

impl GraphIntelCaps {
    pub const CODE_GRAPH: Self = Self {
        god_nodes: GOD_NODE_CAP,
        circular_imports: IMPORT_CYCLE_CAP,
        hotspots: HOTSPOT_CAP,
    };

    pub const UNCAPPED: Self = Self {
        god_nodes: usize::MAX,
        circular_imports: usize::MAX,
        hotspots: usize::MAX,
    };
}

/// One heavily-connected node, in the shape `viz.py:967` indexes.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GodNode {
    pub id: String,
    pub path: String,
    pub name: String,
    pub degree: u32,
    pub fan_in: u32,
    pub fan_out: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_nodes: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub byte_span: Option<usize>,
}

/// One strongly connected component of the file import graph.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ImportCycle {
    pub nodes: Vec<String>,
    pub length: usize,
}

/// One churn × coupling hotspot, in the shape `viz.py:963` indexes.
///
/// `score` is a `f64` rounded to two decimals rather than kept at full
/// precision, matching the Python original's `round(..., 2)`. The rounding is
/// part of the artifact's contract, not a display choice: the value is written
/// into JSON that two runs must render identically, and a 17-digit float whose
/// last digits depend on summation order is how that stops being true.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Hotspot {
    pub path: String,
    pub churn: u32,
    pub fan_in: u32,
    #[serde(default)]
    pub call_fan_in: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_body_nodes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_symbol_bytes: Option<usize>,
    pub score: f64,
}

/// How often each file changed inside the churn window, and whether anyone
/// looked.
///
/// Defined here, where the score that consumes it is defined, rather than in
/// the `devmap-query` module that fills it: `devmap-analyze` cannot depend on
/// `devmap-query` (the dependency runs the other way), and a bare
/// `BTreeMap` parameter would have dropped exactly the `computed` bit this
/// whole change exists to carry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileChurn {
    /// Repo-relative path → commits touching it, within the window.
    pub commits_by_path: BTreeMap<String, u32>,
    /// Whether the history was read at all.
    pub computed: bool,
    /// Why it was not, when it was not.
    pub unavailable_reason: String,
    /// Whether a bound cut the history short, making the counts a lower bound.
    pub truncated: bool,
}

impl FileChurn {
    /// A reading that did not happen, with the reason attached.
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            unavailable_reason: reason.into(),
            ..Self::default()
        }
    }
}

/// The whole report, each list with the bounds of its own cap.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct GraphIntel {
    pub god_nodes: Vec<GodNode>,
    /// Ranked candidates before the cap. Carried so a reader never mistakes
    /// the sample for the population.
    pub god_nodes_total: usize,
    pub circular_imports: Vec<ImportCycle>,
    pub circular_imports_total: usize,
    pub subsystem_cycles: Vec<SubsystemCycle>,
    pub subsystem_cycles_total: usize,
    pub hotspots: Vec<Hotspot>,
    /// Scored candidates before the cap.
    pub hotspots_total: usize,
    /// Whether the churn half was read. `false` means `hotspots` is empty
    /// because nothing looked, and [`Self::hotspots_unavailable_reason`] says
    /// why — the distinction `hotspots_computed` publishes.
    pub hotspots_computed: bool,
    pub hotspots_unavailable_reason: String,
    /// Whether a churn bound cut the history short.
    pub hotspots_churn_truncated: bool,
}

impl GraphIntel {
    pub fn god_nodes_truncated(&self) -> bool {
        self.god_nodes_total > self.god_nodes.len()
    }

    pub fn circular_imports_truncated(&self) -> bool {
        self.circular_imports_total > self.circular_imports.len()
    }

    pub fn subsystem_cycles_truncated(&self) -> bool {
        self.subsystem_cycles_total > self.subsystem_cycles.len()
    }

    pub fn hotspots_truncated(&self) -> bool {
        self.hotspots_total > self.hotspots.len()
    }
}

/// The `inferred` floor, matching `code_graph.rs`'s `INFERRED_FLOOR_MILLIS`.
///
/// Compared in milliconfidence rather than as a float, through the same
/// `confidence_millis` the graph writer uses, because an edge persisted at 0.4
/// reads back from SQLite as something a `>= 0.4` float comparison can reject.
/// Two surfaces disagreeing about which edges count is precisely what a shared
/// rounding helper exists to prevent.
const METRIC_FLOOR_MILLIS: i64 = 400;

fn meets_metric_floor_conf(confidence: f32) -> bool {
    devmap_extract::model::confidence_millis(confidence) >= METRIC_FLOOR_MILLIS
}

fn is_metric_edge_ref(edge: &devmap_resolve::interned::EdgeRef<'_>) -> bool {
    matches!(edge.edge_kind, EdgeKind::Imports | EdgeKind::Calls)
        && meets_metric_floor_conf(edge.confidence.0)
}

/// A node's file, which is everything before the `::` in its id.
fn file_of(node_id: &str) -> &str {
    match node_id.find("::") {
        Some(at) => &node_id[..at],
        None => node_id,
    }
}

/// A node's own name, which is everything after the last `::`.
fn name_of(node_id: &str) -> &str {
    match node_id.rfind("::") {
        Some(at) => &node_id[at + 2..],
        None => node_id,
    }
}

/// Derive `(path, name)` for a [`GodNode`] directly from its canonical `id`.
pub fn god_node_path_and_name(node_id: &str) -> (&str, &str) {
    (file_of(node_id), name_of(node_id))
}

/// Module barrel roots (`__init__.py`, `lib.rs`, `mod.rs`, `index.ts`).
/// Re-exported here for unit tests; delegates to [`crate::arch::is_module_barrel`].
#[cfg(test)]
fn is_package_init(path: &str) -> bool {
    crate::arch::is_module_barrel(path)
}

/// Rank the graph's hubs, find its import cycles, and score its hotspots.
///
/// `known_files` is the set of paths this generation actually indexed. Churn
/// names files git knows about, which includes every deleted, ignored and
/// unindexable one; scoring those would put paths in the artifact that no other
/// list in it mentions, which is the Python original's `if path not in
/// file_paths` rule and the reason it exists.
pub fn graph_intel(
    edges: &[ResolvedEdge],
    churn: &FileChurn,
    known_files: &BTreeSet<&str>,
) -> GraphIntel {
    graph_intel_with_options(edges, churn, known_files, &[], GraphIntelCaps::CODE_GRAPH)
}

/// Like [`graph_intel`], attaching symbol size context to god nodes and file
/// size context to hotspots using [`GraphIntelCaps::CODE_GRAPH`].
pub fn graph_intel_with_sizes(
    edges: &[ResolvedEdge],
    churn: &FileChurn,
    known_files: &BTreeSet<&str>,
    symbol_sizes: &[SymbolSizeRecord],
) -> GraphIntel {
    graph_intel_with_options(
        edges,
        churn,
        known_files,
        symbol_sizes,
        GraphIntelCaps::CODE_GRAPH,
    )
}

/// Full entry point for both static `code_graph.json` emission and interactive
/// `StoreQueryEngine` queries so both surfaces compute identical rankings.
pub fn graph_intel_with_options(
    edges: &[ResolvedEdge],
    churn: &FileChurn,
    known_files: &BTreeSet<&str>,
    symbol_sizes: &[SymbolSizeRecord],
    caps: GraphIntelCaps,
) -> GraphIntel {
    GraphIntel::default()
        .with_god_nodes(edges, symbol_sizes, caps.god_nodes)
        .with_import_cycles(edges, caps.circular_imports)
        .with_subsystem_cycles(edges)
        .with_hotspots(edges, churn, known_files, symbol_sizes, caps.hotspots)
}

/// Static per-file coupling and symbol-size aggregates persisted at build time
/// so `hotspots` can be scored against live [`FileChurn`] at query time without
/// scanning generation edges or `payload_nodes`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FileCouplingRecord {
    pub path: String,
    pub fan_in: u32,
    pub call_fan_in: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_body_nodes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_symbol_bytes: Option<usize>,
}

/// Complete static graph-intelligence precomputation for one generation.
///
/// Captures all ranked `god_nodes` (uncapped), all `circular_imports`
/// (uncapped), and static per-file coupling + size aggregates for every
/// non-test indexed file. Live git churn is intentionally excluded because
/// repository history advances independently of index builds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrecomputedGraphIntel {
    pub god_nodes: Vec<GodNode>,
    pub circular_imports: Vec<ImportCycle>,
    pub file_coupling: Vec<FileCouplingRecord>,
}

/// Compute all static graph-intelligence tables for a generation in one pass.
pub fn compute_precomputed_intel(
    edges: &[ResolvedEdge],
    known_files: &BTreeSet<&str>,
    symbol_sizes: &[SymbolSizeRecord],
) -> PrecomputedGraphIntel {
    let god_nodes = compute_god_nodes(edges, symbol_sizes);
    let circular_imports = compute_import_cycles(edges);
    let file_coupling = compute_file_coupling(edges, known_files, symbol_sizes);
    PrecomputedGraphIntel {
        god_nodes,
        circular_imports,
        file_coupling,
    }
}

/// [`compute_precomputed_intel`] generalized over any [`devmap_resolve::interned::ResolutionView`].
pub fn compute_precomputed_intel_view<R: devmap_resolve::interned::ResolutionView>(
    resolution: &R,
    known_files: &BTreeSet<&str>,
    symbol_sizes: &[SymbolSizeRecord],
) -> PrecomputedGraphIntel {
    let god_nodes = compute_god_nodes_iter(resolution.edges_iter(), symbol_sizes);
    let circular_imports = compute_import_cycles_iter(resolution.edges_iter());
    let file_coupling =
        compute_file_coupling_iter(resolution.edges_iter(), known_files, symbol_sizes);
    PrecomputedGraphIntel {
        god_nodes,
        circular_imports,
        file_coupling,
    }
}

/// Score hotspots from precomputed per-file coupling records and live git churn.
///
/// Returns `(hotspots, hotspots_total)` matching [`GraphIntel::with_hotspots`]
/// byte-for-byte. When `use_size_weights` is `false` (as in `diagnostics`),
/// `size_weight` is fixed at `1.0` and symbol-size fields are omitted.
pub fn score_hotspots_from_coupling<'a, F>(
    churn: &FileChurn,
    mut lookup_coupling: F,
    use_size_weights: bool,
    cap: usize,
) -> (Vec<Hotspot>, usize)
where
    F: FnMut(&str) -> Option<&'a FileCouplingRecord>,
{
    if !churn.computed {
        return (Vec::new(), 0);
    }
    let mut scored: Vec<Hotspot> = churn
        .commits_by_path
        .iter()
        .filter(|(path, _)| !devmap_extract::languages::is_test_path(path))
        .filter_map(|(path, commits)| {
            let rec = lookup_coupling(path.as_str())?;
            let inbound = rec.fan_in;
            let inbound_calls = rec.call_fan_in;
            let (size_weight, symbol_count, total_body_nodes, total_symbol_bytes) =
                if use_size_weights {
                    let weight = match rec.total_body_nodes {
                        Some(nodes) if nodes > 0 => 1.0 + (nodes as f64 / 500.0).ln_1p(),
                        _ => 1.0,
                    };
                    (
                        weight,
                        rec.symbol_count,
                        rec.total_body_nodes,
                        rec.total_symbol_bytes,
                    )
                } else {
                    (1.0, None, None, None)
                };
            let raw = f64::from(*commits) * (1.0 + f64::from(inbound).ln_1p()) * size_weight;
            Some(Hotspot {
                path: path.clone(),
                churn: *commits,
                fan_in: inbound,
                call_fan_in: inbound_calls,
                symbol_count,
                total_body_nodes,
                total_symbol_bytes,
                // Two decimals, as the Python original rounded, so two
                // renderings of one generation are the same bytes.
                score: (raw * 100.0).round() / 100.0,
            })
        })
        .collect();
    scored.sort_by(|left, right| {
        right
            .score
            .partial_cmp(&left.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.path.cmp(&right.path))
    });
    let total = scored.len();
    scored.truncate(cap);
    (scored, total)
}

#[derive(Default)]
struct FileSizeStats {
    symbol_count: usize,
    total_body_nodes: u64,
    total_symbol_bytes: usize,
}

fn compute_god_nodes(edges: &[ResolvedEdge], symbol_sizes: &[SymbolSizeRecord]) -> Vec<GodNode> {
    compute_god_nodes_iter(
        edges
            .iter()
            .map(devmap_resolve::interned::EdgeRef::from_resolved),
        symbol_sizes,
    )
}

fn compute_god_nodes_iter<'a>(
    edges: impl Iterator<Item = devmap_resolve::interned::EdgeRef<'a>>,
    symbol_sizes: &[SymbolSizeRecord],
) -> Vec<GodNode> {
    // Deduplicate `(source_symbol, target_symbol)` pairs so repeated calls
    // or paired import+call edges between the same two symbols count once.
    let mut pairs: BTreeSet<(&'a str, &'a str)> = BTreeSet::new();
    for edge in edges {
        if !is_metric_edge_ref(&edge) {
            continue;
        }
        let (source, target) = (edge.source_symbol, edge.target_symbol);
        if source == target {
            continue;
        }
        pairs.insert((source, target));
    }

    // BTreeMap, not HashMap: the ranking is emitted into an artifact whose
    // bytes must be identical for two renderings of one generation (R4),
    // and a degree tie broken by hash order is exactly how that fails.
    let mut degree: BTreeMap<&str, u32> = BTreeMap::new();
    let mut fan_in: BTreeMap<&str, u32> = BTreeMap::new();
    let mut fan_out: BTreeMap<&str, u32> = BTreeMap::new();
    for (source, target) in pairs {
        *degree.entry(source).or_insert(0) += 1;
        *degree.entry(target).or_insert(0) += 1;
        *fan_out.entry(source).or_insert(0) += 1;
        *fan_in.entry(target).or_insert(0) += 1;
    }

    let mut size_by_id: BTreeMap<&str, (Option<u32>, usize)> = BTreeMap::new();
    for rec in symbol_sizes {
        let byte_span = rec.byte_span();
        size_by_id
            .entry(rec.qualified_name.as_str())
            .and_modify(|(nodes, bytes)| {
                *nodes = match (*nodes, rec.body_nodes) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (Some(a), None) => Some(a),
                    (None, Some(b)) => Some(b),
                    (None, None) => None,
                };
                *bytes = (*bytes).max(byte_span);
            })
            .or_insert((rec.body_nodes, byte_span));
    }

    // Test files are excluded, not merely down-weighted. A shared fixture
    // or mock accumulates enormous fan-in and would crowd out every real
    // hub, which is the failure the Python original names in its docstring.
    let mut ranked: Vec<(&str, u32)> = degree
        .into_iter()
        .filter(|(id, _)| !devmap_extract::languages::is_test_path(file_of(id)))
        .collect();
    // By degree descending, then by id ascending. The second key is not
    // cosmetic: without it a tie is resolved by whatever order the map
    // yielded, and the artifact's bytes change under a reader with nothing
    // about the repository having changed.
    ranked.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(right.0)));

    ranked
        .into_iter()
        .map(|(id, deg)| {
            let (body_nodes, byte_span) = match size_by_id.get(id) {
                Some((nodes, bytes)) => (*nodes, Some(*bytes)),
                None => (None, None),
            };
            GodNode {
                id: id.to_string(),
                path: file_of(id).to_string(),
                name: name_of(id).to_string(),
                degree: deg,
                fan_in: fan_in.get(id).copied().unwrap_or(0),
                fan_out: fan_out.get(id).copied().unwrap_or(0),
                body_nodes,
                byte_span,
            }
        })
        .collect()
}

fn compute_import_cycles(edges: &[ResolvedEdge]) -> Vec<ImportCycle> {
    compute_import_cycles_iter(
        edges
            .iter()
            .map(devmap_resolve::interned::EdgeRef::from_resolved),
    )
}

fn compute_import_cycles_iter<'a>(
    edges: impl Iterator<Item = devmap_resolve::interned::EdgeRef<'a>>,
) -> Vec<ImportCycle> {
    // File-level import edges at or above `METRIC_FLOOR_MILLIS`. A
    // symbol-level edge cannot make a file cycle, and a self-import is not
    // one either.
    let mut index_of: BTreeMap<&'a str, u32> = BTreeMap::new();
    let mut names: Vec<&'a str> = Vec::new();
    let mut pairs: BTreeSet<(u32, u32)> = BTreeSet::new();
    for edge in edges {
        if edge.edge_kind != EdgeKind::Imports || !meets_metric_floor_conf(edge.confidence.0) {
            continue;
        }
        let (source, target) = (edge.source_file, edge.target_file);
        if source == target
            || is_excluded_cycle_path(source)
            || is_excluded_cycle_path(target)
            || devmap_extract::languages::is_test_path(source)
            || devmap_extract::languages::is_test_path(target)
        {
            continue;
        }
        let source_index = match index_of.get(source) {
            Some(existing) => *existing,
            None => {
                let next = names.len() as u32;
                names.push(source);
                index_of.insert(source, next);
                next
            }
        };
        let target_index = match index_of.get(target) {
            Some(existing) => *existing,
            None => {
                let next = names.len() as u32;
                names.push(target);
                index_of.insert(target, next);
                next
            }
        };
        pairs.insert((source_index, target_index));
    }
    let mut adjacency: Vec<Vec<u32>> = vec![Vec::new(); names.len()];
    for (source, target) in pairs {
        adjacency[source as usize].push(target);
    }

    let mut components: Vec<Vec<String>> = strongly_connected_components(&adjacency)
        .into_iter()
        // A component of one is a file, not a cycle.
        .filter(|component| component.len() >= 2)
        .map(|component| {
            let mut members: Vec<String> = component
                .into_iter()
                .map(|index| names[index as usize].to_string())
                .collect();
            members.sort();
            members
        })
        .collect();
    // Smallest first: a two-file cycle is the one somebody can actually
    // break, and a fifty-file component is a fact about the architecture.
    // Tie-broken by contents so the order is not the traversal's.
    components.sort_by(|left, right| left.len().cmp(&right.len()).then_with(|| left.cmp(right)));

    components
        .into_iter()
        .map(|nodes| ImportCycle {
            length: nodes.len(),
            nodes,
        })
        .collect()
}

fn compute_file_coupling(
    edges: &[ResolvedEdge],
    known_files: &BTreeSet<&str>,
    symbol_sizes: &[SymbolSizeRecord],
) -> Vec<FileCouplingRecord> {
    compute_file_coupling_iter(
        edges
            .iter()
            .map(devmap_resolve::interned::EdgeRef::from_resolved),
        known_files,
        symbol_sizes,
    )
}

fn compute_file_coupling_iter<'a>(
    edges: impl Iterator<Item = devmap_resolve::interned::EdgeRef<'a>>,
    known_files: &BTreeSet<&str>,
    symbol_sizes: &[SymbolSizeRecord],
) -> Vec<FileCouplingRecord> {
    // File-level coupling fan-in across metric-grade `Imports` and `Calls`,
    // deduplicated by `(source_file, target_file)`: a file that imports or
    // calls five symbols in another is one coupled file, not five.
    let mut coupling_pairs: BTreeSet<(&'a str, &'a str)> = BTreeSet::new();
    let mut call_pairs: BTreeSet<(&'a str, &'a str)> = BTreeSet::new();
    for edge in edges {
        if !is_metric_edge_ref(&edge) {
            continue;
        }
        let (source, target) = (edge.source_file, edge.target_file);
        if source == target
            || devmap_extract::languages::is_test_path(source)
            || devmap_extract::languages::is_test_path(target)
        {
            continue;
        }
        coupling_pairs.insert((source, target));
        if edge.edge_kind == EdgeKind::Calls {
            call_pairs.insert((source, target));
        }
    }
    let mut fan_in: BTreeMap<&str, u32> = BTreeMap::new();
    for (_, target) in coupling_pairs {
        *fan_in.entry(target).or_insert(0) += 1;
    }
    let mut call_fan_in: BTreeMap<&str, u32> = BTreeMap::new();
    for (_, target) in call_pairs {
        *call_fan_in.entry(target).or_insert(0) += 1;
    }

    let mut file_sizes: BTreeMap<&str, FileSizeStats> = BTreeMap::new();
    for rec in symbol_sizes {
        let stats = file_sizes.entry(rec.file_path.as_str()).or_default();
        stats.symbol_count += 1;
        if let Some(nodes) = rec.body_nodes {
            stats.total_body_nodes = stats.total_body_nodes.saturating_add(u64::from(nodes));
        }
        stats.total_symbol_bytes = stats.total_symbol_bytes.saturating_add(rec.byte_span());
    }

    known_files
        .iter()
        .copied()
        .filter(|path| !devmap_extract::languages::is_test_path(path))
        .map(|path| {
            let size_stats = file_sizes.get(path);
            FileCouplingRecord {
                path: path.to_string(),
                fan_in: fan_in.get(path).copied().unwrap_or(0),
                call_fan_in: call_fan_in.get(path).copied().unwrap_or(0),
                symbol_count: size_stats.map(|s| s.symbol_count),
                total_body_nodes: size_stats.map(|s| s.total_body_nodes),
                total_symbol_bytes: size_stats.map(|s| s.total_symbol_bytes),
            }
        })
        .collect()
}

impl GraphIntel {
    fn with_god_nodes(
        mut self,
        edges: &[ResolvedEdge],
        symbol_sizes: &[SymbolSizeRecord],
        cap: usize,
    ) -> Self {
        let mut ranked = compute_god_nodes(edges, symbol_sizes);
        self.god_nodes_total = ranked.len();
        ranked.truncate(cap);
        self.god_nodes = ranked;
        self
    }

    fn with_import_cycles(mut self, edges: &[ResolvedEdge], cap: usize) -> Self {
        let mut cycles = compute_import_cycles(edges);
        self.circular_imports_total = cycles.len();
        cycles.truncate(cap);
        self.circular_imports = cycles;
        self
    }

    /// Detect strongly connected components at the subsystem level across
    /// high-confidence production `Imports`, `Calls`, `Implements`, and
    /// `Extends` edges.
    fn with_subsystem_cycles(mut self, edges: &[ResolvedEdge]) -> Self {
        let analysis = analyze_architecture(
            edges,
            None,
            DEFAULT_SUBSYSTEM_MIN_CONFIDENCE,
            SUBSYSTEM_CYCLE_CAP,
        );
        self.subsystem_cycles = analysis.subsystem_cycles;
        self.subsystem_cycles_total = analysis.subsystem_cycles_total;
        self
    }

    /// Churn × coupling (× file size context): how often a file changes,
    /// weighted by how much of the repository imports or calls into it and by
    /// its cumulative body size when available.
    ///
    /// `score = commits * (1 + ln(1 + fan_in)) * size_weight`, where
    /// `size_weight = 1 + ln(1 + total_body_nodes / 500)` when symbol sizes
    /// are supplied and `1.0` otherwise.
    fn with_hotspots(
        mut self,
        edges: &[ResolvedEdge],
        churn: &FileChurn,
        known_files: &BTreeSet<&str>,
        symbol_sizes: &[SymbolSizeRecord],
        cap: usize,
    ) -> Self {
        self.hotspots_computed = churn.computed;
        self.hotspots_unavailable_reason = churn.unavailable_reason.clone();
        self.hotspots_churn_truncated = churn.truncated;
        if !churn.computed {
            return self;
        }

        let coupling = compute_file_coupling(edges, known_files, symbol_sizes);
        let coupling_by_path: BTreeMap<&str, &FileCouplingRecord> = coupling
            .iter()
            .map(|rec| (rec.path.as_str(), rec))
            .collect();
        let (scored, total) = score_hotspots_from_coupling(
            churn,
            |path| coupling_by_path.get(path).copied(),
            !symbol_sizes.is_empty(),
            cap,
        );
        self.hotspots_total = total;
        self.hotspots = scored;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_two_node_cycle_is_one_component() {
        let components = strongly_connected_components(&[vec![1], vec![0]]);
        assert_eq!(components.len(), 1);
        assert_eq!(components[0].len(), 2);
    }

    #[test]
    fn a_chain_is_all_singletons() {
        let components = strongly_connected_components(&[vec![1], vec![2], vec![]]);
        assert_eq!(components.len(), 3);
        assert!(components.iter().all(|component| component.len() == 1));
    }

    #[test]
    fn a_long_chain_does_not_overflow_the_stack() {
        // The reason this walk is iterative. A recursive Tarjan on a chain this
        // long overflows a default thread stack.
        let depth = 200_000usize;
        let mut adjacency: Vec<Vec<u32>> = Vec::with_capacity(depth);
        for index in 0..depth {
            adjacency.push(if index + 1 < depth {
                vec![index as u32 + 1]
            } else {
                Vec::new()
            });
        }
        assert_eq!(strongly_connected_components(&adjacency).len(), depth);
    }

    #[test]
    fn package_inits_are_recognised_on_both_separators() {
        assert!(is_package_init("a/b/__init__.py"));
        assert!(is_package_init("a\\b\\__init__.py"));
        assert!(!is_package_init("a/b/init.py"));
    }

    /// A file-level import edge, in the shape the resolver emits.
    fn import_edge(source: &str, target: &str) -> ResolvedEdge {
        ResolvedEdge {
            source_file: source.to_string(),
            target_file: target.to_string(),
            source_symbol: source.to_string(),
            target_symbol: target.to_string(),
            edge_kind: EdgeKind::Imports,
            confidence: devmap_extract::model::Confidence::DETERMINISTIC,
            resolution: None,
            details: None,
            evidence: None,
            access_mode: None,
        }
    }

    fn churn_of(pairs: &[(&str, u32)]) -> FileChurn {
        FileChurn {
            commits_by_path: pairs
                .iter()
                .map(|(path, count)| ((*path).to_string(), *count))
                .collect(),
            computed: true,
            unavailable_reason: String::new(),
            truncated: false,
        }
    }

    #[test]
    fn an_unread_history_produces_no_hotspots_and_keeps_its_reason() {
        let churn = FileChurn::unavailable("not a git repository");
        let known: BTreeSet<&str> = ["a.py"].into_iter().collect();
        let intel = graph_intel(&[], &churn, &known);
        assert!(!intel.hotspots_computed);
        assert_eq!(intel.hotspots_unavailable_reason, "not a git repository");
        assert!(intel.hotspots.is_empty());
        assert_eq!(intel.hotspots_total, 0);
    }

    #[test]
    fn a_read_history_with_nothing_in_it_is_a_computed_empty_answer() {
        // The distinction the marker exists for: this is *not* the same state
        // as the test above, and the artifact must not render them alike.
        let intel = graph_intel(&[], &churn_of(&[]), &BTreeSet::new());
        assert!(intel.hotspots_computed);
        assert!(intel.hotspots.is_empty());
    }

    #[test]
    fn a_churned_path_the_generation_never_indexed_is_not_a_hotspot() {
        let churn = churn_of(&[("deleted.py", 40), ("kept.py", 1)]);
        let known: BTreeSet<&str> = ["kept.py"].into_iter().collect();
        let intel = graph_intel(&[], &churn, &known);
        assert_eq!(intel.hotspots_total, 1);
        assert_eq!(intel.hotspots[0].path, "kept.py");
    }

    #[test]
    fn the_score_is_commits_times_one_plus_log1p_of_fan_in() {
        let churn = churn_of(&[("hub.py", 4)]);
        let known: BTreeSet<&str> = ["hub.py"].into_iter().collect();
        // Three distinct importers, one of them importing twice: fan-in is the
        // number of files, not the number of edges.
        let edges: Vec<ResolvedEdge> = [
            ("a.py", "hub.py"),
            ("b.py", "hub.py"),
            ("c.py", "hub.py"),
            ("a.py", "hub.py"),
        ]
        .into_iter()
        .map(|(source, target)| import_edge(source, target))
        .collect();
        let intel = graph_intel(&edges, &churn, &known);
        assert_eq!(intel.hotspots[0].fan_in, 3);
        let expected = (4.0f64 * (1.0 + 3.0f64.ln_1p()) * 100.0).round() / 100.0;
        assert_eq!(intel.hotspots[0].score, expected);
    }

    #[test]
    fn a_tie_is_broken_by_path_so_two_renderings_agree() {
        let churn = churn_of(&[("b.py", 3), ("a.py", 3), ("c.py", 3)]);
        let known: BTreeSet<&str> = ["a.py", "b.py", "c.py"].into_iter().collect();
        let intel = graph_intel(&[], &churn, &known);
        let paths: Vec<&str> = intel.hotspots.iter().map(|h| h.path.as_str()).collect();
        assert_eq!(paths, vec!["a.py", "b.py", "c.py"]);
    }

    #[test]
    fn a_capped_hotspot_list_still_reports_the_population() {
        let pairs: Vec<(String, u32)> = (0..HOTSPOT_CAP + 7)
            .map(|index| (format!("f{index:03}.py"), index as u32 + 1))
            .collect();
        let churn = FileChurn {
            commits_by_path: pairs.iter().cloned().collect(),
            computed: true,
            ..Default::default()
        };
        let known: BTreeSet<&str> = pairs.iter().map(|(path, _)| path.as_str()).collect();
        let intel = graph_intel(&[], &churn, &known);
        assert_eq!(intel.hotspots.len(), HOTSPOT_CAP);
        assert_eq!(intel.hotspots_total, HOTSPOT_CAP + 7);
        assert!(intel.hotspots_truncated());
        // Ranked before cut: the most-churned file survives the cap.
        assert_eq!(
            intel.hotspots[0].path,
            format!("f{:03}.py", HOTSPOT_CAP + 6)
        );
    }

    #[test]
    fn identity_helpers_split_on_the_symbol_separator() {
        assert_eq!(file_of("a/b.py::Klass::method"), "a/b.py");
        assert_eq!(name_of("a/b.py::Klass::method"), "method");
        assert_eq!(file_of("a/b.py"), "a/b.py");
        assert_eq!(name_of("a/b.py"), "a/b.py");
    }

    fn call_edge(source_sym: &str, target_sym: &str, confidence: f32) -> ResolvedEdge {
        ResolvedEdge {
            source_file: file_of(source_sym).to_string(),
            target_file: file_of(target_sym).to_string(),
            source_symbol: source_sym.to_string(),
            target_symbol: target_sym.to_string(),
            edge_kind: EdgeKind::Calls,
            confidence: devmap_extract::model::Confidence(confidence),
            resolution: None,
            details: None,
            evidence: None,
            access_mode: None,
        }
    }

    fn import_edge_with_confidence(source: &str, target: &str, confidence: f32) -> ResolvedEdge {
        ResolvedEdge {
            source_file: source.to_string(),
            target_file: target.to_string(),
            source_symbol: source.to_string(),
            target_symbol: target.to_string(),
            edge_kind: EdgeKind::Imports,
            confidence: devmap_extract::model::Confidence(confidence),
            resolution: None,
            details: None,
            evidence: None,
            access_mode: None,
        }
    }

    #[test]
    fn god_nodes_deduplicate_symbol_pairs_and_attach_size_context() {
        // Same caller calls `hub` four times and also imports it: must count as
        // one distinct `(source_symbol, target_symbol)` pair, not five.
        let edges = vec![
            call_edge("app/a.py::caller", "core/hub.py::hub", 0.9),
            call_edge("app/a.py::caller", "core/hub.py::hub", 0.9),
            call_edge("app/a.py::caller", "core/hub.py::hub", 0.9),
            ResolvedEdge {
                source_file: "app/a.py".into(),
                target_file: "core/hub.py".into(),
                source_symbol: "app/a.py::caller".into(),
                target_symbol: "core/hub.py::hub".into(),
                edge_kind: EdgeKind::Imports,
                confidence: devmap_extract::model::Confidence(0.9),
                resolution: None,
                details: None,
                evidence: None,
                access_mode: None,
            },
            // Distinct second caller
            call_edge("app/b.py::other", "core/hub.py::hub", 0.8),
            // Self-recursion must not inflate degree
            call_edge("core/hub.py::hub", "core/hub.py::hub", 0.9),
            // Low-confidence edge below METRIC_FLOOR_MILLIS (400) must be ignored
            call_edge("app/c.py::ambig", "core/hub.py::hub", 0.3),
        ];
        let sizes = vec![SymbolSizeRecord {
            file_path: "core/hub.py".into(),
            symbol_name: "hub".into(),
            qualified_name: "core/hub.py::hub".into(),
            kind: devmap_extract::model::SymbolKind::Function,
            span_start: 100,
            span_end: 2600,
            is_exported: true,
            body_nodes: Some(180),
        }];
        let intel = graph_intel_with_sizes(&edges, &FileChurn::default(), &BTreeSet::new(), &sizes);
        let hub = intel
            .god_nodes
            .iter()
            .find(|n| n.id == "core/hub.py::hub")
            .expect("hub present");
        assert_eq!(hub.fan_in, 2);
        assert_eq!(hub.fan_out, 0);
        assert_eq!(hub.degree, 2);
        assert_eq!(hub.body_nodes, Some(180));
        assert_eq!(hub.byte_span, Some(2500));
    }

    #[test]
    fn import_cycles_enforce_metric_floor_and_exempt_multilang_barrels() {
        assert!(is_package_init("pkg/__init__.py"));
        assert!(is_package_init("src/index.ts"));
        assert!(is_package_init("src/index.js"));
        assert!(is_package_init("src/index.tsx"));
        assert!(is_package_init("src/mod.rs"));
        assert!(!is_package_init("src/index.py"));
        assert!(!is_package_init("src/module.rs"));

        let edges = vec![
            // Low-confidence cycle (below METRIC_FLOOR_MILLIS = 400): excluded
            import_edge_with_confidence("low/a.py", "low/b.py", 0.39),
            import_edge_with_confidence("low/b.py", "low/a.py", 0.9),
            // Barrel cycles across Python, TS, JS, Rust: all excluded
            import_edge("py/__init__.py", "py/sub.py"),
            import_edge("py/sub.py", "py/__init__.py"),
            import_edge("ts/index.ts", "ts/sub.ts"),
            import_edge("ts/sub.ts", "ts/index.ts"),
            import_edge("js/index.js", "js/sub.js"),
            import_edge("js/sub.js", "js/index.js"),
            import_edge("rs/mod.rs", "rs/sub.rs"),
            import_edge("rs/sub.rs", "rs/mod.rs"),
            // Genuine cycle at exactly METRIC_FLOOR_MILLIS (0.4): included
            import_edge_with_confidence("real/a.ts", "real/b.ts", 0.4),
            import_edge_with_confidence("real/b.ts", "real/a.ts", 0.8),
        ];
        let intel = graph_intel(&edges, &FileChurn::default(), &BTreeSet::new());
        assert_eq!(intel.circular_imports_total, 1);
        assert_eq!(
            intel.circular_imports[0].nodes,
            vec!["real/a.ts", "real/b.ts"]
        );
    }

    #[test]
    fn import_cycles_exclude_canonical_and_plural_test_files() {
        let edges = vec![
            // Production cycle: must be reported.
            import_edge("src/a.rs", "src/b.rs"),
            import_edge("src/b.rs", "src/a.rs"),
            // Test directory cycle: must be excluded.
            import_edge("rust/devmap-cli/tests/a.rs", "rust/devmap-cli/tests/b.rs"),
            import_edge("rust/devmap-cli/tests/b.rs", "rust/devmap-cli/tests/a.rs"),
            // Plural *_tests.* cycle with production file: must be excluded.
            import_edge("src/core.rs", "src/core_tests.rs"),
            import_edge("src/core_tests.rs", "src/core.rs"),
        ];
        let intel = graph_intel(&edges, &churn_of(&[]), &BTreeSet::new());
        assert_eq!(intel.circular_imports_total, 1);
        assert_eq!(
            intel.circular_imports[0].nodes,
            vec!["src/a.rs".to_string(), "src/b.rs".to_string()]
        );
    }

    #[test]
    fn hotspots_enforce_metric_floor_and_incorporate_call_fan_in_and_file_size() {
        let churn = churn_of(&[("src/big.rs", 4), ("src/small.rs", 4)]);
        let known: BTreeSet<&str> = ["src/big.rs", "src/small.rs"].into_iter().collect();
        let edges = vec![
            // High-confidence call into src/big.rs (no import edge)
            call_edge("src/caller.rs::run", "src/big.rs::work", 0.9),
            // Low-confidence import + call into src/small.rs: must be filtered out
            import_edge_with_confidence("src/x.rs", "src/small.rs", 0.2),
            call_edge("src/y.rs::f", "src/small.rs::g", 0.3),
        ];
        let sizes = vec![
            SymbolSizeRecord {
                file_path: "src/big.rs".into(),
                symbol_name: "work".into(),
                qualified_name: "src/big.rs::work".into(),
                kind: devmap_extract::model::SymbolKind::Function,
                span_start: 0,
                span_end: 8000,
                is_exported: true,
                body_nodes: Some(1000),
            },
            SymbolSizeRecord {
                file_path: "src/small.rs".into(),
                symbol_name: "g".into(),
                qualified_name: "src/small.rs::g".into(),
                kind: devmap_extract::model::SymbolKind::Function,
                span_start: 0,
                span_end: 100,
                is_exported: false,
                body_nodes: Some(10),
            },
        ];
        let intel = graph_intel_with_sizes(&edges, &churn, &known, &sizes);
        assert_eq!(intel.hotspots.len(), 2);
        assert_eq!(intel.hotspots[0].path, "src/big.rs");
        assert_eq!(intel.hotspots[0].fan_in, 1);
        assert_eq!(intel.hotspots[0].call_fan_in, 1);
        assert_eq!(intel.hotspots[0].symbol_count, Some(1));
        assert_eq!(intel.hotspots[0].total_body_nodes, Some(1000));
        assert_eq!(intel.hotspots[0].total_symbol_bytes, Some(8000));

        assert_eq!(intel.hotspots[1].path, "src/small.rs");
        assert_eq!(intel.hotspots[1].fan_in, 0);
        assert_eq!(intel.hotspots[1].call_fan_in, 0);
        assert!(intel.hotspots[0].score > intel.hotspots[1].score);
    }

    #[test]
    fn hotspots_exclude_test_files_and_test_importers() {
        let churn = churn_of(&[
            ("rust/devmap-cli/tests/it.rs", 100),
            ("src/core_tests.rs", 80),
            ("src/widget.tests.ts", 70),
            ("src/widget-tests.js", 60),
            ("src/core.rs", 5),
        ]);
        let known: BTreeSet<&str> = churn.commits_by_path.keys().map(String::as_str).collect();
        let edges = vec![
            import_edge("src/app.rs", "src/core.rs"),
            // Test importers must not inflate production fan-in.
            import_edge("rust/devmap-cli/tests/it.rs", "src/core.rs"),
            import_edge("src/core_tests.rs", "src/core.rs"),
        ];
        let intel = graph_intel(&edges, &churn, &known);
        assert_eq!(intel.hotspots_total, 1);
        assert_eq!(intel.hotspots.len(), 1);
        assert_eq!(intel.hotspots[0].path, "src/core.rs");
        assert_eq!(intel.hotspots[0].fan_in, 1);
    }

    #[test]
    fn import_cycles_exclude_test_paths_and_module_barrels() {
        let edges = vec![
            // Noise: test file cycle
            import_edge("tests/a_test.rs", "src/a.rs"),
            import_edge("src/a.rs", "tests/a_test.rs"),
            // Noise: Rust lib.rs / mod.rs barrel cycle
            import_edge("rust/foo/src/lib.rs", "rust/foo/src/bar.rs"),
            import_edge("rust/foo/src/bar.rs", "rust/foo/src/lib.rs"),
            import_edge("rust/foo/src/sub/mod.rs", "rust/foo/src/sub/item.rs"),
            import_edge("rust/foo/src/sub/item.rs", "rust/foo/src/sub/mod.rs"),
            // Noise: TypeScript index.ts barrel cycle
            import_edge("web/src/index.ts", "web/src/app.ts"),
            import_edge("web/src/app.ts", "web/src/index.ts"),
            // Real cycle between production files
            import_edge("pkg/a/one.py", "pkg/b/two.py"),
            import_edge("pkg/b/two.py", "pkg/a/one.py"),
        ];
        let intel = graph_intel(&edges, &FileChurn::default(), &BTreeSet::new());
        assert_eq!(intel.circular_imports_total, 1);
        assert_eq!(
            intel.circular_imports[0].nodes,
            vec!["pkg/a/one.py", "pkg/b/two.py"]
        );
        assert_eq!(intel.subsystem_cycles_total, 1);
        assert_eq!(intel.subsystem_cycles[0].subsystems, vec!["pkg/a", "pkg/b"]);
    }
}
