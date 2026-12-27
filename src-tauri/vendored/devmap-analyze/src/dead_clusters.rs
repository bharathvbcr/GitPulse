//! Abandoned subsystems that keep themselves alive.
//!
//! Liveness is a one-hop inbound-edge join and never transitive. A subsystem
//! whose functions call each other therefore has an inbound edge on **every**
//! symbol, and the kernel reports zero of it — the classic dead-code case, and
//! the single largest recall hole in the analysis.
//!
//! This is the traversal that closes it: strongly connected components over the
//! resolved call graph, then the components nothing outside them reaches.
//!
//! Three properties the implementation is built around:
//!
//! * **One finding per cluster, not one per member.** A 40-symbol dead cluster
//!   reported 40 times blows past `DEAD_CANDIDATE_CAP` and pushes real
//!   single-symbol findings out of the ranked list. The cluster *is* the
//!   finding.
//! * **Iterative Tarjan.** The natural formulation is recursive, and a 10,000
//!   node cycle is expressible in real code — a generated state machine, a
//!   mutually recursive parser. Recursion there is a stack overflow, which is a
//!   crash rather than a wrong answer, and no `catch_unwind` exists on this
//!   path because the CLI builds with `panic = "abort"`.
//! * **Deterministic edges only.** An ambiguous edge is evidence that a symbol
//!   *may* be called; letting one keep a cluster alive would silently suppress
//!   findings on exactly the speculative ground the confidence ladder exists to
//!   keep out of verdicts.

use devmap_extract::model::{EdgeKind, Extraction};
use devmap_resolve::interned::{EdgeRef, ResolutionView};
use devmap_resolve::model::{Resolution, ResolutionResult, ResolvedEdge};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

#[cfg(all(test, feature = "parse"))]
mod handed_on_sets_tests;

/// Most clusters reported. Shares the reasoning behind `DEAD_CANDIDATE_CAP`:
/// this is a debt list a human reads, and an unbounded one is not read at all.
pub const DEAD_CLUSTER_CAP: usize = 50;

/// Most members named per cluster.
///
/// The count is always exact — `size` is the real membership — and the *list*
/// is a sample. Carrying both is the difference between a capped sample and a
/// capped sample presented as complete.
pub const DEAD_CLUSTER_MEMBER_CAP: usize = 25;

/// Confidence ceiling for a cluster verdict.
///
/// Deliberately inside the `inferred` band (0.4–0.89) and never `extracted`. A
/// cluster verdict rests on the *whole graph* being complete in a way a
/// single-symbol verdict does not: one missed call edge anywhere into the
/// component makes the entire finding wrong, where the same missed edge costs a
/// single-symbol finding only itself. That is a strictly weaker claim and it
/// gets a strictly lower tier.
pub const DEAD_CLUSTER_CONFIDENCE: f32 = 0.5;

/// Confidence for a cluster something reaches through evidence the resolver
/// could not bind.
///
/// The single-symbol cascade already prices exactly this evidence: an ambiguous
/// caller is `only_ambiguous_callers` at 0.4, and an unresolved site naming the
/// symbol is [`crate::UNRESOLVED_NAMESAKE_REASON`] at 0.4. The component pass
/// excluded both from `is_reaching_edge` — correctly, because a guess must not
/// keep a cluster alive — and then never looked at them again, so the identical
/// evidence produced 0.4 for one symbol and 0.5 for a component containing it.
///
/// Measured on the fixture in `clusters_read_the_defect_ledger.rs`: one call
/// site, one ambiguity, two candidates. `Widget.alpha` came back at 0.4 saying
/// "only ambiguous callers"; `Task.alpha` came back inside a cluster at 0.5
/// saying it was "reached by nothing outside the component", which the edge
/// list contradicts. The stronger claim carried the higher confidence and the
/// more absolute prose.
///
/// Equal to the single-symbol tier rather than below it: the evidence is the
/// same, and the component's extra weakness is already priced by
/// `ExtractionCoverage::cap_cluster`, which compounds over the membership.
pub const DEAD_CLUSTER_QUALIFIED_CONFIDENCE: f32 = 0.4;

/// A group of symbols that reference only each other, reachable from nothing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeadClusterReport {
    pub cluster_id: u32,
    /// Graph ids of the members, sorted, capped at [`DEAD_CLUSTER_MEMBER_CAP`].
    pub members: Vec<String>,
    /// The real membership count, never the length of `members`.
    pub size: usize,
    pub confidence: f32,
    pub reason: String,
    /// Whether test-scoped code reaches any member of this production-unreachable
    /// cluster (`Unreferenced` or `TestedOnly`). `None` only for legacy payloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_reachability: Option<crate::TestReachability>,
    /// Exact count of distinct test-scoped entry callers reaching this cluster.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_caller_count: Option<u32>,
}

/// One unreachable file with calibrated confidence and parent dead-cluster id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnreachableFileEntry {
    pub path: String,
    pub confidence: f32,
    /// Parent dead cluster id (`None` when all declared symbols were peeled dead
    /// without belonging to a dead cycle cluster).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cluster_id: Option<u32>,
}

/// The scan, with what it had to leave out.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DeadClusterScan {
    pub clusters: Vec<DeadClusterReport>,
    /// Files whose every declared symbol sits in a dead cluster.
    ///
    /// This is what makes `unreachable_files` answerable. The key shipped
    /// hardcoded `[]` beside an unconditional
    /// `liveness_unreachable_unreliable: true`, so four Python consumers
    /// suppressed it permanently and it was a third state — neither a computed
    /// empty nor an honest absence.
    ///
    /// **Not a BFS from entry roots.** That is the computation the `unreliable`
    /// flag was warning about, and it is genuinely noisy for routers, dynamic
    /// imports and JSX. This is a different and much narrower claim: every
    /// symbol this file declares belongs to a component that nothing outside
    /// reaches, where "reaches" already excludes ambiguous edges and already
    /// exempts anything exported or wired. A file with one live symbol does not
    /// qualify.
    pub unreachable_files: Vec<String>,
    /// Per-file unreachable entries carrying calibrated confidence and parent
    /// dead-cluster id. Empty on older persisted scans that only stored
    /// `unreachable_files`; use [`Self::resolved_unreachable_files`] for
    /// backward-compatible reading.
    #[serde(default)]
    pub unreachable_files_detailed: Vec<UnreachableFileEntry>,
    /// Clusters found but not reported, because of [`DEAD_CLUSTER_CAP`].
    pub truncated_clusters: usize,
    /// Whether the graph was too large to walk at all. See
    /// [`DEAD_CLUSTER_MAX_NODES`].
    pub refused_oversized_graph: bool,
}

impl DeadClusterScan {
    /// The clusters to publish, or `None` when the pass refused to walk.
    ///
    /// Every surface that carries this scan needs the same conditional, and
    /// three of them wrote it — or rather, three of them wrote `clusters`
    /// straight through and rendered "the graph was too large to walk" as *the
    /// pass ran and found no abandoned subsystems*: the query response, the
    /// `code_graph.json` artifact, and the consumer manifest. A refusal leaves
    /// `clusters` empty, so a field-for-field copy is indistinguishable from a
    /// clean corpus at every one of them.
    ///
    /// Answered here rather than at each surface, with [`Self::incomplete_reason`]
    /// as its other half, so a fourth consumer inherits the distinction instead
    /// of having to know about it.
    pub fn reported_clusters(&self) -> Option<&[DeadClusterReport]> {
        if self.refused_oversized_graph {
            None
        } else {
            Some(&self.clusters)
        }
    }

    /// Why [`Self::reported_clusters`] is `None`, when it is `None` because the
    /// pass ran and refused.
    ///
    /// A reader told only that no scan is recorded will rebuild, and the
    /// rebuild walks the same graph and refuses again — so the ceiling is named
    /// rather than merely alluded to, which also lets a reader judge how far
    /// past it their repository is.
    pub fn incomplete_reason(&self) -> Option<String> {
        self.refused_oversized_graph.then(|| {
            format!(
                "the call graph exceeded {DEAD_CLUSTER_MAX_NODES} distinct symbols, \
                 so no component scan ran for this generation"
            )
        })
    }

    /// Return per-file unreachable entries, synthesizing conservative fallback
    /// records for legacy persisted scans that recorded `unreachable_files`
    /// without `unreachable_files_detailed`.
    pub fn resolved_unreachable_files(&self) -> Vec<UnreachableFileEntry> {
        if !self.unreachable_files_detailed.is_empty() || self.unreachable_files.is_empty() {
            return self.unreachable_files_detailed.clone();
        }
        self.unreachable_files
            .iter()
            .map(|path| UnreachableFileEntry {
                path: path.clone(),
                confidence: DEAD_CLUSTER_CONFIDENCE,
                cluster_id: None,
            })
            .collect()
    }
}

/// The most distinct symbols the scan will hold before refusing.
///
/// Tarjan is linear, so this is not about asymptotics — it is about the memory
/// three index vectors over every node cost on a graph this kernel has measured
/// at 944,000 edges. Refusing loudly beats a walk that succeeds by consuming
/// the machine, and `refused_oversized_graph` says which happened rather than
/// leaving an empty result to read as "no dead clusters".
///
/// **Exactly this many, inclusive.** The guard is `names.len() >= MAX` *before*
/// a push, so a graph of exactly 400,000 distinct symbols is walked and the
/// 400,001st refuses the whole scan. The old wording — "beyond this many" —
/// described the same behaviour ambiguously enough that a reader could take the
/// boundary either way, and a bound whose edge is a matter of interpretation is
/// how an off-by-one becomes a load-bearing accident.
pub const DEAD_CLUSTER_MAX_NODES: usize = 400_000;

/// Whether this edge relates two *symbols* at all.
///
/// Structural edges say where a symbol lives, not that anything uses it —
/// `Contains` alone would put every symbol in a file into one component with
/// the file.
///
/// `Imports` is excluded for a different and sharper reason: an import edge
/// carries the **file path** in both symbol positions, so `a.py -> b.py ->
/// a.py` — an ordinary circular import, and TypeScript barrels and Python
/// packages are full of them — is a two-node strongly connected component in
/// the very graph this pass walks. Nothing came of it only because all three
/// `File`-symbol construction sites emit `is_exported: true`, which puts every
/// file into `externally_reachable_symbols`. That is a load-bearing dependency
/// on an unstated property of a different crate: the day a `File` node stops
/// reading as exported — a reasonable change, since a file node is not public
/// API — every circular import in every repository becomes a dead cluster.
///
/// Dropping them costs nothing that could ever have been a finding. Import
/// edges connect file nodes only, liveness never reports a `SymbolKind::File`,
/// and "a cluster of files" is not the claim this pass makes. It also shrinks
/// the graph Tarjan walks by one node per file plus every import edge.
fn is_symbol_edge_ref(edge: &EdgeRef<'_>) -> bool {
    !matches!(
        edge.edge_kind,
        EdgeKind::Contains | EdgeKind::Defines | EdgeKind::MemberOf | EdgeKind::Imports
    )
}

fn is_reaching_edge_ref(edge: &EdgeRef<'_>) -> bool {
    if !is_symbol_edge_ref(edge) {
        return false;
    }
    !edge.resolution.is_some_and(|resolution| {
        resolution.is_unproven_candidate_set()
            || matches!(resolution, Resolution::Unresolved { .. })
    })
}

fn is_symbol_edge(edge: &ResolvedEdge) -> bool {
    !matches!(
        edge.edge_kind,
        EdgeKind::Contains | EdgeKind::Defines | EdgeKind::MemberOf | EdgeKind::Imports
    )
}

/// Whether this edge is evidence that its target is reached.
///
/// Ambiguous and unresolved edges are excluded because a cluster kept alive by
/// a guess is a finding silently suppressed. They are not *forgotten*, though —
/// see [`qualifying_symbols`], which is where the same evidence that demotes a
/// single symbol reaches the component verdict.
fn is_reaching_edge(edge: &ResolvedEdge) -> bool {
    if !is_symbol_edge(edge) {
        return false;
    }
    !edge.resolution.as_deref().is_some_and(|resolution| {
        resolution.is_unproven_candidate_set()
            || matches!(resolution, Resolution::Unresolved { .. })
    })
}

/// Symbols something reaches through evidence the resolver could not bind.
///
/// Two sources, and they are exactly the two the single-symbol cascade already
/// reads:
///
/// * an **ambiguous or unresolved edge** naming the symbol — the fan-out
///   `is_reaching_edge` refuses to count as reaching, which is right, but which
///   is still evidence that *something* meant this name;
/// * the **unresolved ledger**, filtered by [`crate::liveness::
///   unresolved_namesake_names`] so the two passes cannot drift about which
///   classes admit a veto.
///
/// Both the qualified name and the short name are recorded, because a cluster
/// member is identified by its full `file::Type.method` id while an unresolved
/// row carries only the callee spelling.
fn qualifying_symbols<'a, R: ResolutionView>(
    resolution: &'a R,
    unresolved_names: &'a BTreeSet<String>,
    test_scope: &crate::liveness::TestScopeIndex,
) -> BTreeSet<&'a str> {
    let mut named: BTreeSet<&'a str> = BTreeSet::new();
    for edge in resolution.edges_iter() {
        if !is_symbol_edge_ref(&edge) {
            continue;
        }
        if test_scope.is_test_source(edge.source_file, edge.source_symbol) {
            continue;
        }
        if edge.resolution.is_some_and(|resolution| {
            resolution.is_unproven_candidate_set()
                || matches!(resolution, Resolution::Unresolved { .. })
        }) {
            named.insert(edge.target_symbol);
        }
    }
    named.extend(unresolved_names.iter().map(String::as_str));
    named
}

/// Whether any member of this component is named by unbindable evidence.
///
/// A member id is `file.py::Type.method`; the ledger's half of
/// [`qualifying_symbols`] holds bare callee names, so both spellings are tried.
fn component_is_qualified(members: &[String], qualifying: &BTreeSet<&str>) -> bool {
    members.iter().any(|member| {
        if qualifying.contains(member.as_str()) {
            return true;
        }
        let short = member.rsplit("::").next().unwrap_or(member);
        if qualifying.contains(short) {
            return true;
        }
        // `Type.method` also answers to `method`, which is what an unresolved
        // receiver-qualified call site records.
        short
            .rsplit_once('.')
            .is_some_and(|(_, bare)| qualifying.contains(bare))
    })
}

/// Strongly connected components, iteratively.
///
/// Tarjan's algorithm with the recursion made explicit. The `call_stack` holds
/// `(node, next child index)` so a resumed frame continues where it left off,
/// which is what the recursive form gets from the language.
///
/// Returns components in reverse topological order, as Tarjan does; callers
/// here do not depend on that, but changing it silently would be a trap.
pub(crate) fn strongly_connected_components(adjacency: &[Vec<u32>]) -> Vec<Vec<u32>> {
    let n = adjacency.len();
    const UNVISITED: u32 = u32::MAX;

    let mut index = vec![UNVISITED; n];
    let mut lowlink = vec![0u32; n];
    let mut on_stack = vec![false; n];
    let mut stack: Vec<u32> = Vec::new();
    let mut components: Vec<Vec<u32>> = Vec::new();
    let mut next_index: u32 = 0;

    for root in 0..n {
        if index[root] != UNVISITED {
            continue;
        }
        // `(node, position in that node's adjacency list)`.
        let mut call_stack: Vec<(u32, usize)> = vec![(root as u32, 0)];
        index[root] = next_index;
        lowlink[root] = next_index;
        next_index += 1;
        stack.push(root as u32);
        on_stack[root] = true;

        while let Some(&mut (node, ref mut child_position)) = call_stack.last_mut() {
            let neighbours = &adjacency[node as usize];
            if *child_position < neighbours.len() {
                let child = neighbours[*child_position];
                *child_position += 1;
                if index[child as usize] == UNVISITED {
                    index[child as usize] = next_index;
                    lowlink[child as usize] = next_index;
                    next_index += 1;
                    stack.push(child);
                    on_stack[child as usize] = true;
                    call_stack.push((child, 0));
                } else if on_stack[child as usize] {
                    lowlink[node as usize] = lowlink[node as usize].min(index[child as usize]);
                }
                continue;
            }

            // This node's children are exhausted: close it out.
            call_stack.pop();
            if let Some(&(parent, _)) = call_stack.last() {
                lowlink[parent as usize] = lowlink[parent as usize].min(lowlink[node as usize]);
            }
            if lowlink[node as usize] == index[node as usize] {
                let mut component = Vec::new();
                while let Some(member) = stack.pop() {
                    on_stack[member as usize] = false;
                    component.push(member);
                    if member == node {
                        break;
                    }
                }
                components.push(component);
            }
        }
    }
    components
}

/// Find components of the resolved call graph that nothing outside reaches.
///
/// Derives the evidence sets itself; a caller that already holds them (the
/// liveness pass builds all three) uses [`dead_clusters_with_peeled`] and skips
/// the second walk of the corpus.
pub fn dead_clusters(extractions: &[Extraction], resolution: &ResolutionResult) -> DeadClusterScan {
    let exempt = crate::liveness::exempt_symbol_names(extractions, resolution);
    let unresolved_names: BTreeSet<String> = crate::liveness::unresolved_namesake_names(resolution)
        .into_iter()
        .map(str::to_string)
        .collect();
    dead_clusters_with(extractions, resolution, &exempt, &unresolved_names)
}

/// [`dead_clusters`] over evidence sets the caller already built.
///
/// **Invariant the caller owns:** `exempt` equals
/// `liveness::exempt_symbol_names(extractions, resolution)` and
/// `unresolved_names` equals `liveness::unresolved_namesake_names(resolution)`
/// for these very arguments. Passing sets from a different corpus silently
/// changes which components are reported. `LivenessOutcome::exempt_names` and
/// `LivenessOutcome::unresolved_names` satisfy it, and a test pins that.
pub fn dead_clusters_with(
    extractions: &[Extraction],
    resolution: &ResolutionResult,
    exempt: &BTreeSet<String>,
    unresolved_names: &BTreeSet<String>,
) -> DeadClusterScan {
    let peeled_dead = crate::liveness::peeled_dead_symbol_names(extractions, resolution);
    dead_clusters_with_peeled(
        extractions,
        resolution,
        exempt,
        unresolved_names,
        &peeled_dead,
    )
}

/// [`dead_clusters_with`] reusing the already-peeled dead symbol set from
/// `analyze_liveness_with_coverage`.
///
/// Running over the residual unpeeled subgraph removes dead entries into cycles
/// (`A -> B <-> C`) so they no longer block SCC detection, prevents duplicating
/// peeled dead symbols across both `dead_symbols` and `dead_clusters`, and lets
/// `unreachable_files` cover files made solely of dead chains, cycles, and
/// cycle tails.
pub(crate) fn dead_clusters_with_peeled<R: ResolutionView>(
    extractions: &[Extraction],
    resolution: &R,
    exempt: &BTreeSet<String>,
    unresolved_names: &BTreeSet<String>,
    peeled_dead: &BTreeSet<String>,
) -> DeadClusterScan {
    let test_scope = crate::liveness::TestScopeIndex::from_extractions(extractions);

    // Pass 1 (production reachability): node ids assigned in first-seen order
    // over non-test reaching edges. `resolution.edges` is sorted by the
    // resolver (R4), so the ids — and therefore the cluster ids below — are
    // stable across runs.
    let mut id_of: HashMap<&str, u32> = HashMap::new();
    let mut names: Vec<&str> = Vec::new();
    let mut reaching: Vec<(u32, u32)> = Vec::new();

    for edge in resolution.edges_iter() {
        if !is_reaching_edge_ref(&edge) {
            continue;
        }
        if test_scope.is_test_source(edge.source_file, edge.source_symbol) {
            continue;
        }
        let source: &str = edge.source_symbol;
        let target: &str = edge.target_symbol;
        if peeled_dead.contains(source) || peeled_dead.contains(target) {
            continue;
        }
        let source_id = match id_of.get(source) {
            Some(existing) => *existing,
            None => {
                if names.len() >= DEAD_CLUSTER_MAX_NODES {
                    return DeadClusterScan {
                        refused_oversized_graph: true,
                        ..Default::default()
                    };
                }
                let id = names.len() as u32;
                names.push(source);
                id_of.insert(source, id);
                id
            }
        };
        let target_id = match id_of.get(target) {
            Some(existing) => *existing,
            None => {
                if names.len() >= DEAD_CLUSTER_MAX_NODES {
                    return DeadClusterScan {
                        refused_oversized_graph: true,
                        ..Default::default()
                    };
                }
                let id = names.len() as u32;
                names.push(target);
                id_of.insert(target, id);
                id
            }
        };
        reaching.push((source_id, target_id));
    }

    if names.is_empty() {
        let unreachable_files_detailed = files_wholly_inside_clusters(
            extractions,
            &BTreeSet::new(),
            peeled_dead,
            &HashMap::new(),
        );
        let unreachable_files = unreachable_files_detailed
            .iter()
            .map(|entry| entry.path.clone())
            .collect();
        return DeadClusterScan {
            unreachable_files,
            unreachable_files_detailed,
            ..Default::default()
        };
    }

    let mut adjacency: Vec<Vec<u32>> = vec![Vec::new(); names.len()];
    for (source, target) in &reaching {
        adjacency[*source as usize].push(*target);
    }

    let components = strongly_connected_components(&adjacency);

    // Which component each node landed in, so an edge can be classified as
    // internal or incoming in constant time.
    let mut component_of: Vec<u32> = vec![u32::MAX; names.len()];
    for (component_id, members) in components.iter().enumerate() {
        for member in members {
            component_of[*member as usize] = component_id as u32;
        }
    }

    // Distinct external components with an edge into each component.
    let mut external_inbound: Vec<Vec<u32>> = vec![Vec::new(); components.len()];
    for (source, target) in &reaching {
        let from = component_of[*source as usize];
        let into = component_of[*target as usize];
        if from != into {
            external_inbound[into as usize].push(from);
        }
    }
    for inbound in &mut external_inbound {
        inbound.sort_unstable();
        inbound.dedup();
    }

    let eligibility = crate::liveness::corpus_symbol_eligibility(extractions, resolution, exempt);
    let qualifying = qualifying_symbols(resolution, unresolved_names, &test_scope);

    struct PendingCluster {
        cluster_id: u32,
        member_names: Vec<String>,
    }

    // Tarjan returns components in reverse topological order. Iterating in
    // reverse visits sources before sinks, so a dead cycle is discovered before
    // any dead tail (`A <-> B -> C`) or downstream cycle (`A <-> B -> C <-> D`)
    // that only it reaches.
    let mut owner_cluster: Vec<Option<usize>> = vec![None; components.len()];
    let mut pending_clusters: Vec<PendingCluster> = Vec::new();
    for component_id in (0..components.len()).rev() {
        let members = &components[component_id];
        if members
            .iter()
            .any(|id| eligibility.excluded.contains(names[*id as usize]))
        {
            continue;
        }

        let inbound = &external_inbound[component_id];
        if inbound
            .iter()
            .any(|from_comp| owner_cluster[*from_comp as usize].is_none())
        {
            continue;
        }

        let is_cycle = members.len() > 1
            || members
                .first()
                .is_some_and(|node| adjacency[*node as usize].contains(node));

        if is_cycle {
            let member_names: Vec<String> = members
                .iter()
                .map(|id| names[*id as usize].to_string())
                .collect();
            let cluster_idx = pending_clusters.len();
            pending_clusters.push(PendingCluster {
                cluster_id: component_id as u32,
                member_names,
            });
            owner_cluster[component_id] = Some(cluster_idx);
        } else if !inbound.is_empty() {
            // Non-cycle component reached solely by dead cluster(s) / dead
            // tails (`A <-> B -> C`). Attach it deterministically to the
            // earliest owning cluster so every participating symbol is reported
            // once without duplicating it into `dead_symbols`.
            let Some(owner_idx) = inbound
                .iter()
                .filter_map(|from_comp| owner_cluster[*from_comp as usize])
                .min()
            else {
                continue;
            };
            for id in members {
                pending_clusters[owner_idx]
                    .member_names
                    .push(names[*id as usize].to_string());
            }
            owner_cluster[component_id] = Some(owner_idx);
        }
    }

    let mut clustered_symbols: BTreeSet<String> = BTreeSet::new();
    for pending in &mut pending_clusters {
        pending.member_names.sort();
        pending.member_names.dedup();
        clustered_symbols.extend(pending.member_names.iter().cloned());
    }

    // Pass 2 (test reachability): compute test reachability and exact distinct
    // test entry caller count for every production-unreachable cluster over
    // test-scoped edges and dead production nodes (bounded by
    // `DEAD_CLUSTER_MAX_NODES`).
    let test_graph = if !pending_clusters.is_empty() {
        let mut dead_prod_qualified: HashSet<&str> =
            HashSet::with_capacity(clustered_symbols.len() + peeled_dead.len());
        dead_prod_qualified.extend(clustered_symbols.iter().map(String::as_str));
        dead_prod_qualified.extend(peeled_dead.iter().map(String::as_str));
        let mut dead_prod_by_file_name: HashMap<(&str, &str), Vec<&str>> = HashMap::new();
        for ext in extractions {
            for sym in &ext.symbols {
                if dead_prod_qualified.contains(sym.qualified_name.as_str()) {
                    dead_prod_by_file_name
                        .entry((ext.file_path.as_str(), sym.name.as_str()))
                        .or_default()
                        .push(sym.qualified_name.as_str());
                }
            }
        }
        Some(crate::liveness::TestReachabilityGraph::build(
            resolution,
            &test_scope,
            &dead_prod_qualified,
            &dead_prod_by_file_name,
        ))
    } else {
        None
    };

    let mut found: Vec<DeadClusterReport> = Vec::new();
    let mut symbol_cluster_meta: HashMap<String, (u32, f32)> = HashMap::new();
    for pending in pending_clusters {
        let size = pending.member_names.len();
        let shown = size.min(DEAD_CLUSTER_MEMBER_CAP);
        let qualified = component_is_qualified(&pending.member_names, &qualifying);
        let module_private_proof = pending
            .member_names
            .iter()
            .find_map(|name| eligibility.module_private.get(name).map(String::as_str));
        let (confidence, reason) = if qualified {
            (
                DEAD_CLUSTER_QUALIFIED_CONFIDENCE,
                qualified_cluster_reason(size, shown),
            )
        } else if let Some(proof) = module_private_proof {
            (
                DEAD_CLUSTER_QUALIFIED_CONFIDENCE,
                module_private_cluster_reason(size, shown, proof),
            )
        } else {
            (DEAD_CLUSTER_CONFIDENCE, cluster_reason(size, shown))
        };
        for member in &pending.member_names {
            symbol_cluster_meta.insert(member.clone(), (pending.cluster_id, confidence));
        }
        let (test_reachability, test_caller_count) = match &test_graph {
            Some(graph) => {
                let member_refs: Vec<&str> =
                    pending.member_names.iter().map(String::as_str).collect();
                let (reach, count) = graph.classify_targets(&member_refs);
                (Some(reach), Some(count))
            }
            None => (Some(crate::TestReachability::Unreferenced), Some(0)),
        };
        found.push(DeadClusterReport {
            cluster_id: pending.cluster_id,
            members: pending.member_names.into_iter().take(shown).collect(),
            size,
            confidence,
            reason,
            test_reachability,
            test_caller_count,
        });
    }

    // Largest first: a 40-symbol abandoned subsystem is worth more of a
    // reader's attention than a two-function recursion, and the cap below has
    // to keep the ones that matter.
    found.sort_by(|left, right| {
        right
            .size
            .cmp(&left.size)
            .then_with(|| left.cluster_id.cmp(&right.cluster_id))
    });
    let truncated_clusters = found.len().saturating_sub(DEAD_CLUSTER_CAP);
    found.truncate(DEAD_CLUSTER_CAP);

    // Derived after truncation deliberately: the *file* claim rests on the
    // dead symbols and clusters that were found, not on the ones that fit in
    // the report. Basing it on the truncated list would make a file's
    // reachability depend on how many other clusters happened to exist.
    let unreachable_files_detailed = files_wholly_inside_clusters(
        extractions,
        &clustered_symbols,
        peeled_dead,
        &symbol_cluster_meta,
    );
    let unreachable_files = unreachable_files_detailed
        .iter()
        .map(|entry| entry.path.clone())
        .collect();

    DeadClusterScan {
        clusters: found,
        unreachable_files,
        unreachable_files_detailed,
        truncated_clusters,
        refused_oversized_graph: false,
    }
}

/// Files every one of whose declared symbols is dead (in a dead cluster, dead
/// cycle tail, or peeled dead chain).
///
/// The `File` symbol itself is excluded from the test: it is the node the file
/// *is*, not something the file declares, and it never joins a call cycle. A
/// file that declares nothing else is skipped entirely rather than counted
/// unreachable, because "declares nothing" is not evidence of anything.
///
/// Parse-failed, call-blind, and non-candidate files (`!file_liveness().is_candidate()`)
/// are excluded so broken, unextracted, or exempt files are never reported.
///
/// When a file's symbols span multiple dead clusters, the entry conservatively
/// takes the minimum parent cluster confidence (breaking ties by lowest
/// `cluster_id`).
fn files_wholly_inside_clusters(
    extractions: &[Extraction],
    clustered: &BTreeSet<String>,
    peeled_dead: &BTreeSet<String>,
    symbol_cluster_meta: &HashMap<String, (u32, f32)>,
) -> Vec<UnreachableFileEntry> {
    if clustered.is_empty() && peeled_dead.is_empty() {
        return Vec::new();
    }
    let mut by_path: std::collections::BTreeMap<String, UnreachableFileEntry> =
        std::collections::BTreeMap::new();
    for ext in extractions {
        if !ext.file_liveness().is_candidate()
            || crate::liveness::is_parse_failed_outcome(&ext.parse_outcome)
            || ext.is_call_blind()
        {
            continue;
        }
        let declared: Vec<_> = ext
            .symbols
            .iter()
            .filter(|symbol| symbol.kind != devmap_extract::model::SymbolKind::File)
            .collect();
        if declared.is_empty() {
            continue;
        }
        if !declared.iter().all(|symbol| {
            clustered.contains(&symbol.qualified_name)
                || peeled_dead.contains(&symbol.qualified_name)
        }) {
            continue;
        }
        let mut best: Option<(f32, u32)> = None;
        for symbol in &declared {
            if let Some(&(cid, conf)) = symbol_cluster_meta.get(&symbol.qualified_name) {
                best = Some(match best {
                    None => (conf, cid),
                    Some((cur_conf, cur_cid)) => {
                        if conf < cur_conf || (conf == cur_conf && cid < cur_cid) {
                            (conf, cid)
                        } else {
                            (cur_conf, cur_cid)
                        }
                    }
                });
            }
        }
        let entry = match best {
            Some((confidence, cid)) => UnreachableFileEntry {
                path: ext.file_path.clone(),
                confidence,
                cluster_id: Some(cid),
            },
            None => UnreachableFileEntry {
                path: ext.file_path.clone(),
                confidence: DEAD_CLUSTER_CONFIDENCE,
                cluster_id: None,
            },
        };
        by_path
            .entry(ext.file_path.clone())
            .and_modify(|existing| {
                if entry.confidence < existing.confidence
                    || (entry.confidence == existing.confidence
                        && entry.cluster_id < existing.cluster_id)
                {
                    *existing = entry.clone();
                }
            })
            .or_insert(entry);
    }
    by_path.into_values().collect()
}

fn cluster_reason(size: usize, shown: usize) -> String {
    let mut reason = if size == 1 {
        // A one-member strongly-connected component is a symbol that calls
        // itself. "1 symbols that reference only each other" is not merely
        // ungrammatical: it describes a group, and a reader looking for the
        // other members of a group that has none reads the finding as
        // truncated. Recursion is the whole of why a self-loop hides from the
        // one-hop join, so the sentence says that instead.
        recursive_cluster_reason()
    } else {
        format!(
            "{size} symbols that reference only each other, reached by nothing outside the \
             component — an abandoned cycle is invisible to the one-hop liveness join, because \
             every member has an inbound edge from another member"
        )
    };
    append_sample_note(&mut reason, size, shown);
    reason
}

/// The self-recursion wording, shared by both reason builders so a one-member
/// component reads the same way whichever tier reports it.
fn recursive_cluster_reason() -> String {
    "1 symbol that only calls itself, reached by nothing else — a recursive function is \
     invisible to the one-hop liveness join, because its one inbound edge is its own"
        .to_string()
}

/// The reason for a component something reaches through evidence the resolver
/// could not bind.
///
/// A separate sentence rather than a suffix on the one above, because the first
/// clause of that sentence — "reached by nothing outside the component" — is
/// exactly what stops being true here, and appending a caveat to a false claim
/// leaves the false claim in the text an agent reads first.
fn qualified_cluster_reason(size: usize, shown: usize) -> String {
    if size == 1 {
        let mut reason = recursive_cluster_reason();
        reason.push_str(
            " — except that something outside it names the symbol through a call the resolver \
             could not bind, so \"nothing reaches it\" is a statement about the resolver rather \
             than about the code",
        );
        append_sample_note(&mut reason, size, shown);
        return reason;
    }
    let mut reason = format!(
        "{size} symbols that reference only each other, and something outside the component \
         names one of them through a call the resolver could not bind — an ambiguous \
         candidate, or an unresolved site. So the cycle may well be abandoned, but \"nothing \
         reaches it\" is a statement about the resolver rather than about the code, and this \
         is reported at the same tier a single symbol with the same evidence gets"
    );
    append_sample_note(&mut reason, size, shown);
    reason
}

/// The reason for a component containing an exported symbol confined by a
/// `module_private_proof` (such as Rust `pub(crate)` or Go `internal/`).
///
/// Reported at the unconfirmed tier (`DEAD_CLUSTER_QUALIFIED_CONFIDENCE`),
/// matching single-symbol `exported_unreferenced` handling.
fn module_private_cluster_reason(size: usize, shown: usize, proof: &str) -> String {
    let mut reason = if size == 1 {
        format!(
            "{} — includes an exported symbol confined to this module ({}: {proof})",
            recursive_cluster_reason(),
            crate::EXPORTED_UNREFERENCED
        )
    } else {
        format!(
            "{size} symbols that reference only each other, reached by nothing outside the \
             component — includes an exported symbol confined to this module ({}: {proof})",
            crate::EXPORTED_UNREFERENCED
        )
    };
    append_sample_note(&mut reason, size, shown);
    reason
}

/// One owner for the truncation note, so a capped sample says so whichever
/// reason it carries.
fn append_sample_note(reason: &mut String, size: usize, shown: usize) {
    if shown < size {
        reason.push_str(&format!("; {shown} of {size} members listed"));
    }
}

// ---------------------------------------------------------------------------
// Partitioned per-repository SCC condensation & quotient-graph merge
// ---------------------------------------------------------------------------

/// One super-node in a repository's exported boundary quotient graph.
///
/// Represents a single non-locally-live local SCC that either contains a
/// boundary symbol or lies on a path between boundary symbols.
#[derive(Debug, Clone)]
pub struct QuotientNode {
    /// Exact number of symbols in this local SCC.
    pub size: usize,
    /// Sorted sample of member names, capped at [`DEAD_CLUSTER_MEMBER_CAP`].
    pub sample_members: Vec<String>,
    /// True if this local SCC is itself a cycle (`size > 1` or self-loop).
    pub is_local_cycle: bool,
    /// True if this singleton local SCC can be peeled by Kahn peeling when all
    /// of its inbound edges are removed.
    pub is_peelable: bool,
    /// True if any member is named by ambiguous or unresolved evidence.
    pub is_qualified: bool,
    /// First module-private proof among members, if any.
    pub module_private_proof: Option<String>,
    /// Distinct local test entry callers reaching this SCC.
    pub local_test_callers: Vec<String>,
}

/// One non-locally-live local SCC on the sink side of a repository's
/// condensation DAG (`reaches_from_inbound && !can_reach_outbound`).
///
/// Sink nodes cannot participate in cross-repo cycles, so global Tarjan never
/// walks them; a single linear topological sweep resolves them after the
/// compact quotient graph finishes.
#[derive(Debug, Clone)]
pub struct SinkSccNode {
    pub size: usize,
    pub sample_members: Vec<String>,
    pub is_local_cycle: bool,
    pub is_peelable: bool,
    pub is_qualified: bool,
    pub module_private_proof: Option<String>,
    pub local_test_callers: Vec<String>,
    /// Local indices into `RepoSccSummary::quotient_nodes` with edges into this sink node.
    pub inbound_quotient: Vec<u32>,
    /// Earlier local indices into `RepoSccSummary::sink_nodes` with edges into this sink node.
    pub inbound_sink: Vec<u32>,
}

/// Dependency of a candidate file's declared symbol on a non-finalized local SCC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileDeclDep {
    Quotient(u32),
    Sink(u32),
}

/// Compact per-file declaration summary retained for exact `unreachable_files`
/// computation without holding `Extraction` payloads across repositories.
#[derive(Debug, Clone)]
pub struct RepoFileDeclSummary {
    pub file_path: String,
    pub deps: Vec<FileDeclDep>,
}

/// Compact per-repository SCC condensation summary exported to the federated
/// dead-code coordinator.
#[derive(Debug, Clone, Default)]
pub struct RepoSccSummary {
    pub repo: String,
    pub refused_oversized_graph: bool,
    pub refused_reason: Option<String>,
    pub quotient_nodes: Vec<QuotientNode>,
    pub quotient_edges: Vec<(u32, u32)>,
    pub sink_nodes: Vec<SinkSccNode>,
    pub local_dead_clusters: Vec<DeadClusterReport>,
    pub locally_live_outbound_symbols: BTreeSet<String>,
    pub locally_peeled_outbound_symbols: BTreeSet<String>,
    pub inbound_symbol_to_node: HashMap<String, u32>,
    pub outbound_symbol_to_node: HashMap<String, u32>,
    pub candidate_files: Vec<RepoFileDeclSummary>,
    pub test_files: HashSet<String>,
    pub test_symbols: HashSet<String>,
    /// For each test-scoped outbound boundary symbol, the distinct local test
    /// entry callers that reach it (including itself if it is a test entry).
    pub test_outbound_entries: HashMap<String, Vec<String>>,
}

/// Compute a compact per-repository SCC condensation summary.
///
/// Only non-locally-live SCCs on or bridging the cross-repo boundary enter
/// `quotient_nodes`; purely internal dead clusters are finalized locally and
/// sink-side SCCs are stored in topological order for a linear post-global
/// sweep. If the repository's local production graph exceeds `max_local_nodes`,
/// returns a summary with `refused_oversized_graph = true`.
#[allow(clippy::too_many_arguments)]
pub fn summarize_repo_scc(
    repo: &str,
    extractions: &[Extraction],
    resolution: &ResolutionResult,
    exempt: &BTreeSet<String>,
    unresolved_names: &BTreeSet<String>,
    inbound_boundary: &BTreeSet<String>,
    outbound_boundary: &BTreeSet<String>,
    max_local_nodes: usize,
) -> RepoSccSummary {
    let test_scope = crate::liveness::TestScopeIndex::from_extractions(extractions);
    let eligibility = crate::liveness::corpus_symbol_eligibility(extractions, resolution, exempt);
    let qualifying = qualifying_symbols(resolution, unresolved_names, &test_scope);

    // Track all declared non-File symbols so undeclared/external nodes in edges
    // are treated as non-peelable (live), matching `dead_clusters_with`.
    let mut declared_symbols: HashSet<&str> = HashSet::new();
    for ext in extractions {
        for sym in &ext.symbols {
            if sym.kind != devmap_extract::model::SymbolKind::File {
                declared_symbols.insert(sym.qualified_name.as_str());
            }
        }
    }

    let mut id_of: HashMap<&str, u32> = HashMap::new();
    let mut names: Vec<&str> = Vec::new();
    let mut reaching: Vec<(u32, u32)> = Vec::new();

    for edge in &resolution.edges {
        if !is_reaching_edge(edge) {
            continue;
        }
        if test_scope.is_test_source(&edge.source_file, &edge.source_symbol) {
            continue;
        }
        let source = edge.source_symbol.as_str();
        let target = edge.target_symbol.as_str();
        let source_id = match id_of.get(source) {
            Some(&existing) => existing,
            None => {
                if names.len() >= max_local_nodes {
                    return RepoSccSummary {
                        repo: repo.to_string(),
                        refused_oversized_graph: true,
                        refused_reason: Some(format!(
                            "repository `{repo}` call graph exceeded {max_local_nodes} distinct symbols, so no component scan ran"
                        )),
                        ..Default::default()
                    };
                }
                let id = names.len() as u32;
                names.push(source);
                id_of.insert(source, id);
                id
            }
        };
        let target_id = match id_of.get(target) {
            Some(&existing) => existing,
            None => {
                if names.len() >= max_local_nodes {
                    return RepoSccSummary {
                        repo: repo.to_string(),
                        refused_oversized_graph: true,
                        refused_reason: Some(format!(
                            "repository `{repo}` call graph exceeded {max_local_nodes} distinct symbols, so no component scan ran"
                        )),
                        ..Default::default()
                    };
                }
                let id = names.len() as u32;
                names.push(target);
                id_of.insert(target, id);
                id
            }
        };
        reaching.push((source_id, target_id));
    }

    // Intern any declared non-excluded inbound boundary symbol that had no
    // local edges, so cross-repo edges can land on it and form cross-repo
    // cycles or dead tails.
    for sym in inbound_boundary {
        if id_of.contains_key(sym.as_str()) {
            continue;
        }
        if !declared_symbols.contains(sym.as_str()) || eligibility.excluded.contains(sym.as_str()) {
            continue;
        }
        if names.len() >= max_local_nodes {
            return RepoSccSummary {
                repo: repo.to_string(),
                refused_oversized_graph: true,
                refused_reason: Some(format!(
                    "repository `{repo}` call graph exceeded {max_local_nodes} distinct symbols, so no component scan ran"
                )),
                ..Default::default()
            };
        }
        let id = names.len() as u32;
        names.push(sym.as_str());
        id_of.insert(sym.as_str(), id);
    }

    let mut adjacency: Vec<Vec<u32>> = vec![Vec::new(); names.len()];
    for &(src, tgt) in &reaching {
        adjacency[src as usize].push(tgt);
    }

    let components = strongly_connected_components(&adjacency);
    let num_comps = components.len();
    let mut component_of: Vec<u32> = vec![u32::MAX; names.len()];
    for (comp_id, members) in components.iter().enumerate() {
        for &m in members {
            component_of[m as usize] = comp_id as u32;
        }
    }

    let mut comp_out: Vec<Vec<u32>> = vec![Vec::new(); num_comps];
    let mut comp_in: Vec<Vec<u32>> = vec![Vec::new(); num_comps];
    for &(src, tgt) in &reaching {
        let from = component_of[src as usize];
        let into = component_of[tgt as usize];
        if from != into {
            comp_out[from as usize].push(into);
            comp_in[into as usize].push(from);
        }
    }
    for adj in &mut comp_out {
        adj.sort_unstable();
        adj.dedup();
    }
    for adj in &mut comp_in {
        adj.sort_unstable();
        adj.dedup();
    }

    let mut has_excluded = vec![false; num_comps];
    let mut is_local_cycle = vec![false; num_comps];
    let mut is_qualified = vec![false; num_comps];
    let mut module_private_proof: Vec<Option<String>> = vec![None; num_comps];
    let mut has_inbound = vec![false; num_comps];
    let mut has_outbound = vec![false; num_comps];
    let mut is_peelable = vec![false; num_comps];
    let mut comp_sorted_sample: Vec<Vec<String>> = vec![Vec::new(); num_comps];

    for (cid, members) in components.iter().enumerate() {
        let cycle = members.len() > 1
            || members
                .first()
                .is_some_and(|node| adjacency[*node as usize].contains(node));
        is_local_cycle[cid] = cycle;

        let mut member_names: Vec<&str> = members.iter().map(|&id| names[id as usize]).collect();
        member_names.sort_unstable();
        member_names.dedup();

        let mut excl = false;
        let mut qual = false;
        let mut mp_proof: Option<String> = None;
        for &m in &member_names {
            if !declared_symbols.contains(m) || eligibility.excluded.contains(m) {
                excl = true;
            }
            if !qual {
                if qualifying.contains(m) {
                    qual = true;
                } else {
                    let short = m.rsplit("::").next().unwrap_or(m);
                    if qualifying.contains(short)
                        || short
                            .rsplit_once('.')
                            .is_some_and(|(_, bare)| qualifying.contains(bare))
                    {
                        qual = true;
                    }
                }
            }
            if mp_proof.is_none() {
                if let Some(proof) = eligibility.module_private.get(m) {
                    mp_proof = Some(proof.clone());
                }
            }
            if inbound_boundary.contains(m) {
                has_inbound[cid] = true;
            }
            if outbound_boundary.contains(m) {
                has_outbound[cid] = true;
            }
        }
        has_excluded[cid] = excl;
        is_qualified[cid] = qual;
        module_private_proof[cid] = mp_proof;
        is_peelable[cid] = !cycle && !excl && !qual;
        comp_sorted_sample[cid] = member_names
            .into_iter()
            .take(DEAD_CLUSTER_MEMBER_CAP)
            .map(str::to_string)
            .collect();
    }

    // Forward topological sweep (Tarjan emits reverse topological order, so
    // `(0..num_comps).rev()` visits sources before sinks).
    let mut locally_live = vec![false; num_comps];
    let mut reaches_from_inbound = vec![false; num_comps];
    for cid in (0..num_comps).rev() {
        let live = has_excluded[cid] || comp_in[cid].iter().any(|&p| locally_live[p as usize]);
        locally_live[cid] = live;
        if !live {
            reaches_from_inbound[cid] = has_inbound[cid]
                || comp_in[cid]
                    .iter()
                    .any(|&p| !locally_live[p as usize] && reaches_from_inbound[p as usize]);
        }
    }

    // Backward topological sweep for outbound reachability through non-live SCCs.
    let mut can_reach_outbound = vec![false; num_comps];
    for cid in 0..num_comps {
        if locally_live[cid] {
            continue;
        }
        can_reach_outbound[cid] = has_outbound[cid]
            || comp_out[cid]
                .iter()
                .any(|&s| !locally_live[s as usize] && can_reach_outbound[s as usize]);
    }

    // Compute local test entry callers reaching each non-locally-live SCC and
    // each test-scoped outbound boundary symbol.
    let (local_test_callers_by_comp, test_outbound_entries) = compute_local_test_callers(
        extractions,
        resolution,
        &test_scope,
        &id_of,
        &component_of,
        &locally_live,
        num_comps,
        outbound_boundary,
        max_local_nodes,
    );

    // Collect outbound boundary symbols that are locally live or unconditionally
    // peeled dead (including those with no local edges).
    let mut locally_live_outbound_symbols: BTreeSet<String> = BTreeSet::new();
    let mut locally_peeled_outbound_symbols: BTreeSet<String> = BTreeSet::new();
    for sym in outbound_boundary {
        if let Some(&node_id) = id_of.get(sym.as_str()) {
            let cid = component_of[node_id as usize] as usize;
            if locally_live[cid] {
                locally_live_outbound_symbols.insert(sym.clone());
            }
        } else {
            // No local edges at all.
            if !declared_symbols.contains(sym.as_str())
                || eligibility.excluded.contains(sym.as_str())
                || component_is_qualified(std::slice::from_ref(sym), &qualifying)
            {
                locally_live_outbound_symbols.insert(sym.clone());
            } else {
                // Non-excluded, non-qualified, not inbound_boundary (otherwise it
                // would have been interned above): unconditionally peeled dead.
                locally_peeled_outbound_symbols.insert(sym.clone());
            }
        }
    }

    // Classify every non-locally-live SCC:
    // - Isolated: `!reaches_from_inbound && !can_reach_outbound` -> resolve locally.
    // - Quotient: `has_inbound || can_reach_outbound` -> export to global quotient graph.
    // - Sink: `reaches_from_inbound && !has_inbound && !can_reach_outbound` -> linear post-sweep.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum CompBucket {
        LocallyLive,
        Isolated,
        Quotient(u32),
        Sink(u32),
    }

    let mut bucket = vec![CompBucket::LocallyLive; num_comps];
    let mut quotient_nodes: Vec<QuotientNode> = Vec::new();
    let mut sink_nodes: Vec<SinkSccNode> = Vec::new();
    let mut isolated_comps: Vec<usize> = Vec::new();

    // Assign quotient and sink IDs in topological order `(0..num_comps).rev()`.
    for cid in (0..num_comps).rev() {
        if locally_live[cid] {
            continue;
        }
        if !reaches_from_inbound[cid] && !can_reach_outbound[cid] {
            bucket[cid] = CompBucket::Isolated;
            isolated_comps.push(cid);
        } else if has_inbound[cid] || can_reach_outbound[cid] {
            let qid = quotient_nodes.len() as u32;
            bucket[cid] = CompBucket::Quotient(qid);
            quotient_nodes.push(QuotientNode {
                size: components[cid].len(),
                sample_members: comp_sorted_sample[cid].clone(),
                is_local_cycle: is_local_cycle[cid],
                is_peelable: is_peelable[cid],
                is_qualified: is_qualified[cid],
                module_private_proof: module_private_proof[cid].clone(),
                local_test_callers: local_test_callers_by_comp[cid].clone(),
            });
        } else {
            let sid = sink_nodes.len() as u32;
            bucket[cid] = CompBucket::Sink(sid);
            let mut inbound_quotient = Vec::new();
            let mut inbound_sink = Vec::new();
            for &p in &comp_in[cid] {
                match bucket[p as usize] {
                    CompBucket::Quotient(qid) => inbound_quotient.push(qid),
                    CompBucket::Sink(psid) => inbound_sink.push(psid),
                    CompBucket::LocallyLive | CompBucket::Isolated => {}
                }
            }
            sink_nodes.push(SinkSccNode {
                size: components[cid].len(),
                sample_members: comp_sorted_sample[cid].clone(),
                is_local_cycle: is_local_cycle[cid],
                is_peelable: is_peelable[cid],
                is_qualified: is_qualified[cid],
                module_private_proof: module_private_proof[cid].clone(),
                local_test_callers: local_test_callers_by_comp[cid].clone(),
                inbound_quotient,
                inbound_sink,
            });
        }
    }

    // Build quotient edges and boundary symbol maps.
    let mut quotient_edges: Vec<(u32, u32)> = Vec::new();
    let mut inbound_symbol_to_node: HashMap<String, u32> = HashMap::new();
    let mut outbound_symbol_to_node: HashMap<String, u32> = HashMap::new();
    for cid in 0..num_comps {
        let CompBucket::Quotient(src_q) = bucket[cid] else {
            continue;
        };
        for &target_c in &comp_out[cid] {
            if let CompBucket::Quotient(tgt_q) = bucket[target_c as usize] {
                quotient_edges.push((src_q, tgt_q));
            }
        }
        for &node_id in &components[cid] {
            let sym = names[node_id as usize];
            if inbound_boundary.contains(sym) {
                inbound_symbol_to_node.insert(sym.to_string(), src_q);
            }
            if outbound_boundary.contains(sym) {
                outbound_symbol_to_node.insert(sym.to_string(), src_q);
            }
        }
    }

    // Resolve purely isolated SCCs locally (Kahn peeling + local dead clusters).
    let mut isolated_peeled = vec![false; num_comps];
    let mut isolated_dead = vec![false; num_comps];
    let mut local_dead_clusters: Vec<DeadClusterReport> = Vec::new();

    if !isolated_comps.is_empty() {
        let mut iso_in_deg: HashMap<usize, usize> = HashMap::with_capacity(isolated_comps.len());
        let mut peel_q: VecDeque<usize> = VecDeque::new();
        for &cid in &isolated_comps {
            let deg = comp_in[cid]
                .iter()
                .filter(|&&p| bucket[p as usize] == CompBucket::Isolated)
                .count();
            iso_in_deg.insert(cid, deg);
            if is_peelable[cid] && deg == 0 {
                isolated_peeled[cid] = true;
                isolated_dead[cid] = true;
                peel_q.push_back(cid);
            }
        }
        while let Some(u) = peel_q.pop_front() {
            for &v_u32 in &comp_out[u] {
                let v = v_u32 as usize;
                if bucket[v] != CompBucket::Isolated || isolated_peeled[v] {
                    continue;
                }
                if let Some(d) = iso_in_deg.get_mut(&v) {
                    *d = d.saturating_sub(1);
                    if *d == 0 && is_peelable[v] {
                        isolated_peeled[v] = true;
                        isolated_dead[v] = true;
                        peel_q.push_back(v);
                    }
                }
            }
        }

        // `isolated_comps` is already in topological order `(0..num_comps).rev()`.
        struct LocalPending {
            size: usize,
            sample_members: Vec<String>,
            is_qualified: bool,
            module_private_proof: Option<String>,
            test_callers: BTreeSet<String>,
        }
        let mut owner: HashMap<usize, Option<usize>> = HashMap::with_capacity(isolated_comps.len());
        let mut pending: Vec<LocalPending> = Vec::new();

        for &cid in &isolated_comps {
            if isolated_peeled[cid] {
                continue;
            }
            let active_in: Vec<usize> = comp_in[cid]
                .iter()
                .map(|&p| p as usize)
                .filter(|&p| bucket[p] == CompBucket::Isolated && !isolated_peeled[p])
                .collect();
            if active_in
                .iter()
                .any(|p| owner.get(p).copied().flatten().is_none())
            {
                owner.insert(cid, None);
                continue;
            }
            if is_local_cycle[cid] {
                let idx = pending.len();
                pending.push(LocalPending {
                    size: components[cid].len(),
                    sample_members: comp_sorted_sample[cid].clone(),
                    is_qualified: is_qualified[cid],
                    module_private_proof: module_private_proof[cid].clone(),
                    test_callers: local_test_callers_by_comp[cid].iter().cloned().collect(),
                });
                owner.insert(cid, Some(idx));
                isolated_dead[cid] = true;
            } else if !active_in.is_empty() {
                if let Some(owner_idx) = active_in
                    .iter()
                    .filter_map(|p| owner.get(p).copied().flatten())
                    .min()
                {
                    let target = &mut pending[owner_idx];
                    target.size += components[cid].len();
                    target
                        .sample_members
                        .extend(comp_sorted_sample[cid].iter().cloned());
                    target.sample_members.sort();
                    target.sample_members.dedup();
                    target.sample_members.truncate(DEAD_CLUSTER_MEMBER_CAP);
                    target.is_qualified |= is_qualified[cid];
                    if target.module_private_proof.is_none() {
                        target.module_private_proof = module_private_proof[cid].clone();
                    }
                    target
                        .test_callers
                        .extend(local_test_callers_by_comp[cid].iter().cloned());
                    owner.insert(cid, Some(owner_idx));
                    isolated_dead[cid] = true;
                }
            } else {
                owner.insert(cid, None);
            }
        }

        for (idx, p) in pending.into_iter().enumerate() {
            let shown = p.size.min(DEAD_CLUSTER_MEMBER_CAP);
            let (confidence, reason) = if p.is_qualified {
                (
                    DEAD_CLUSTER_QUALIFIED_CONFIDENCE,
                    qualified_cluster_reason(p.size, shown),
                )
            } else if let Some(ref proof) = p.module_private_proof {
                (
                    DEAD_CLUSTER_QUALIFIED_CONFIDENCE,
                    module_private_cluster_reason(p.size, shown, proof),
                )
            } else {
                (DEAD_CLUSTER_CONFIDENCE, cluster_reason(p.size, shown))
            };
            let test_count = p.test_callers.len() as u32;
            let test_reach = if test_count > 0 {
                crate::TestReachability::TestedOnly
            } else {
                crate::TestReachability::Unreferenced
            };
            local_dead_clusters.push(DeadClusterReport {
                cluster_id: idx as u32,
                members: p.sample_members.into_iter().take(shown).collect(),
                size: p.size,
                confidence,
                reason,
                test_reachability: Some(test_reach),
                test_caller_count: Some(test_count),
            });
        }
    }

    // Build compact `candidate_files` for exact `unreachable_files` resolution.
    let mut candidate_files: Vec<RepoFileDeclSummary> = Vec::new();
    for ext in extractions {
        if !ext.file_liveness().is_candidate()
            || crate::liveness::is_parse_failed_outcome(&ext.parse_outcome)
            || ext.is_call_blind()
        {
            continue;
        }
        let mut has_any_declared = false;
        let mut can_be_unreachable = true;
        let mut deps: Vec<FileDeclDep> = Vec::new();

        for sym in &ext.symbols {
            if sym.kind == devmap_extract::model::SymbolKind::File {
                continue;
            }
            has_any_declared = true;
            let qname = sym.qualified_name.as_str();
            if let Some(&node_id) = id_of.get(qname) {
                let cid = component_of[node_id as usize] as usize;
                match bucket[cid] {
                    CompBucket::LocallyLive => {
                        can_be_unreachable = false;
                        break;
                    }
                    CompBucket::Isolated => {
                        if !isolated_dead[cid] {
                            can_be_unreachable = false;
                            break;
                        }
                    }
                    CompBucket::Quotient(qid) => deps.push(FileDeclDep::Quotient(qid)),
                    CompBucket::Sink(sid) => deps.push(FileDeclDep::Sink(sid)),
                }
            } else {
                // Declared symbol with no local edges and not interned as an
                // inbound boundary: dead iff not excluded, not test-scoped,
                // and not qualified.
                if eligibility.excluded.contains(qname)
                    || sym.is_test_scoped
                    || test_scope.is_test_source(&ext.file_path, qname)
                    || component_is_qualified(
                        std::slice::from_ref(&sym.qualified_name),
                        &qualifying,
                    )
                {
                    can_be_unreachable = false;
                    break;
                }
            }
        }

        if has_any_declared && can_be_unreachable {
            candidate_files.push(RepoFileDeclSummary {
                file_path: ext.file_path.clone(),
                deps,
            });
        }
    }

    RepoSccSummary {
        repo: repo.to_string(),
        refused_oversized_graph: false,
        refused_reason: None,
        quotient_nodes,
        quotient_edges,
        sink_nodes,
        local_dead_clusters,
        locally_live_outbound_symbols,
        locally_peeled_outbound_symbols,
        inbound_symbol_to_node,
        outbound_symbol_to_node,
        candidate_files,
        test_files: test_scope.test_files,
        test_symbols: test_scope.test_symbols,
        test_outbound_entries,
    }
}

/// Compute distinct local test entry callers reaching each non-locally-live SCC
/// and each test-scoped outbound boundary symbol.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn compute_local_test_callers<'a>(
    extractions: &'a [Extraction],
    resolution: &'a ResolutionResult,
    test_scope: &crate::liveness::TestScopeIndex,
    prod_id_of: &HashMap<&str, u32>,
    component_of: &[u32],
    locally_live: &[bool],
    num_comps: usize,
    outbound_boundary: &BTreeSet<String>,
    max_nodes: usize,
) -> (Vec<Vec<String>>, HashMap<String, Vec<String>>) {
    let mut comp_callers: Vec<Vec<String>> = vec![Vec::new(); num_comps];
    let mut test_outbound_entries: HashMap<String, Vec<String>> = HashMap::new();

    if test_scope.test_files.is_empty() && test_scope.test_symbols.is_empty() {
        return (comp_callers, test_outbound_entries);
    }

    // Map `(file_path, short_name) -> Vec<qualified_name>` for non-locally-live symbols.
    let mut non_live_by_file_name: HashMap<(&str, &str), Vec<&str>> = HashMap::new();
    let mut non_live_set: HashSet<&str> = HashSet::new();
    for ext in extractions {
        for sym in &ext.symbols {
            let qname = sym.qualified_name.as_str();
            let is_non_live = match prod_id_of.get(qname) {
                Some(&id) => !locally_live[component_of[id as usize] as usize],
                None => false,
            };
            if is_non_live {
                non_live_set.insert(qname);
                non_live_by_file_name
                    .entry((ext.file_path.as_str(), sym.name.as_str()))
                    .or_default()
                    .push(qname);
            }
        }
    }

    let mut id_of: HashMap<&str, u32> = HashMap::new();
    let mut names: Vec<&str> = Vec::new();
    let mut is_test_node: Vec<bool> = Vec::new();
    let mut edges: Vec<(u32, u32)> = Vec::new();

    let intern = |name: &'a str,
                  is_test: bool,
                  id_of: &mut HashMap<&'a str, u32>,
                  names: &mut Vec<&'a str>,
                  is_test_node: &mut Vec<bool>|
     -> Option<u32> {
        if let Some(&existing) = id_of.get(name) {
            if is_test {
                is_test_node[existing as usize] = true;
            }
            return Some(existing);
        }
        if names.len() >= max_nodes {
            return None;
        }
        let id = names.len() as u32;
        names.push(name);
        is_test_node.push(is_test);
        id_of.insert(name, id);
        Some(id)
    };

    for edge in &resolution.edges {
        if !is_reaching_edge(edge) {
            continue;
        }
        let src_is_test = test_scope.is_test_source(&edge.source_file, &edge.source_symbol);
        let src_is_non_live = !src_is_test && non_live_set.contains(edge.source_symbol.as_str());
        if !src_is_test && !src_is_non_live {
            continue;
        }
        let tgt_is_test = test_scope.is_test_source(&edge.target_file, &edge.target_symbol);
        let mut targets: Vec<(&str, bool)> = Vec::new();
        if tgt_is_test {
            targets.push((edge.target_symbol.as_str(), true));
        } else {
            if non_live_set.contains(edge.target_symbol.as_str()) {
                targets.push((edge.target_symbol.as_str(), false));
            }
            if let Some(short_name) = edge.target_symbol.rsplit("::").next() {
                if let Some(qnames) =
                    non_live_by_file_name.get(&(edge.target_file.as_str(), short_name))
                {
                    for &qname in qnames {
                        if qname != edge.target_symbol.as_str() {
                            targets.push((qname, false));
                        }
                    }
                }
            }
        }
        if targets.is_empty() {
            continue;
        }
        let Some(src_id) = intern(
            edge.source_symbol.as_str(),
            src_is_test,
            &mut id_of,
            &mut names,
            &mut is_test_node,
        ) else {
            break;
        };
        for (tgt_name, t_is_test) in targets {
            let Some(tgt_id) = intern(
                tgt_name,
                t_is_test,
                &mut id_of,
                &mut names,
                &mut is_test_node,
            ) else {
                break;
            };
            if src_id != tgt_id {
                edges.push((src_id, tgt_id));
            }
        }
    }

    if names.is_empty() {
        return (comp_callers, test_outbound_entries);
    }

    let n = names.len();
    let mut rev_adj: Vec<Vec<u32>> = vec![Vec::new(); n];
    let mut has_test_predecessor = vec![false; n];
    for &(src, tgt) in &edges {
        rev_adj[tgt as usize].push(src);
        if is_test_node[src as usize] {
            has_test_predecessor[tgt as usize] = true;
        }
    }
    for adj in &mut rev_adj {
        adj.sort_unstable();
        adj.dedup();
    }

    let mut is_test_entry = vec![false; n];
    for (i, &name) in names.iter().enumerate() {
        if is_test_node[i]
            && (test_scope.test_harness_entries.contains(name) || !has_test_predecessor[i])
        {
            is_test_entry[i] = true;
        }
    }

    // Reverse BFS helper from a start node to collect distinct test entry names.
    let collect_entries = |start: u32| -> Vec<String> {
        let mut entries = BTreeSet::new();
        let mut visited = HashSet::new();
        let mut q = VecDeque::new();
        visited.insert(start);
        q.push_back(start);
        while let Some(u) = q.pop_front() {
            if is_test_entry[u as usize] {
                entries.insert(names[u as usize].to_string());
            }
            for &prev in &rev_adj[u as usize] {
                if visited.insert(prev) {
                    q.push_back(prev);
                }
            }
        }
        entries.into_iter().collect()
    };

    // Populate `comp_callers` for every non-locally-live SCC touched by a test node.
    let mut comp_entry_sets: Vec<BTreeSet<String>> = vec![BTreeSet::new(); num_comps];
    for (&name, &tid) in &id_of {
        if is_test_node[tid as usize] {
            continue;
        }
        if let Some(&prod_id) = prod_id_of.get(name) {
            let cid = component_of[prod_id as usize] as usize;
            if !locally_live[cid] {
                for entry in collect_entries(tid) {
                    comp_entry_sets[cid].insert(entry);
                }
            }
        }
    }
    for (cid, set) in comp_entry_sets.into_iter().enumerate() {
        if !set.is_empty() {
            comp_callers[cid] = set.into_iter().collect();
        }
    }

    // Populate `test_outbound_entries` for test-scoped outbound boundary symbols.
    for sym in outbound_boundary {
        if let Some(&tid) = id_of.get(sym.as_str()) {
            if is_test_node[tid as usize] {
                let entries = collect_entries(tid);
                if !entries.is_empty() {
                    test_outbound_entries.insert(sym.clone(), entries);
                }
            }
        }
    }

    (comp_callers, test_outbound_entries)
}

/// Merge per-repository SCC condensation summaries with synthesized cross-repo
/// edges and run iterative Tarjan over the compact quotient graph.
///
/// Produces dead-cluster and unreachable-file verdicts matching monolithic
/// [`dead_clusters_with`] without assembling all raw workspace symbols and
/// edges into a single supergraph.
pub fn merge_partitioned_dead_clusters(
    summaries: &[RepoSccSummary],
    cross_repo_edges: &[ResolvedEdge],
    max_quotient_nodes: usize,
) -> DeadClusterScan {
    if summaries.iter().any(|s| s.refused_oversized_graph) {
        return DeadClusterScan {
            refused_oversized_graph: true,
            ..Default::default()
        };
    }

    // Assign global quotient node IDs `0..total_q`.
    let mut repo_q_offset: Vec<usize> = Vec::with_capacity(summaries.len());
    let mut total_q: usize = 0;
    for summary in summaries {
        repo_q_offset.push(total_q);
        total_q = total_q.saturating_add(summary.quotient_nodes.len());
        if total_q > max_quotient_nodes {
            return DeadClusterScan {
                refused_oversized_graph: true,
                ..Default::default()
            };
        }
    }

    // Build global lookup tables for cross-repo boundary resolution.
    let mut inbound_map: HashMap<&str, u32> = HashMap::new();
    let mut outbound_map: HashMap<&str, u32> = HashMap::new();
    let mut live_outbound: HashSet<&str> = HashSet::new();
    let mut peeled_outbound: HashSet<&str> = HashSet::new();
    let mut all_test_files: HashSet<&str> = HashSet::new();
    let mut all_test_symbols: HashSet<&str> = HashSet::new();
    let mut all_test_outbound_entries: HashMap<&str, &[String]> = HashMap::new();

    for (ridx, summary) in summaries.iter().enumerate() {
        let offset = repo_q_offset[ridx] as u32;
        for (sym, &local_q) in &summary.inbound_symbol_to_node {
            inbound_map.insert(sym.as_str(), offset + local_q);
        }
        for (sym, &local_q) in &summary.outbound_symbol_to_node {
            outbound_map.insert(sym.as_str(), offset + local_q);
        }
        for sym in &summary.locally_live_outbound_symbols {
            live_outbound.insert(sym.as_str());
        }
        for sym in &summary.locally_peeled_outbound_symbols {
            peeled_outbound.insert(sym.as_str());
        }
        for f in &summary.test_files {
            all_test_files.insert(f.as_str());
        }
        for s in &summary.test_symbols {
            all_test_symbols.insert(s.as_str());
        }
        for (sym, entries) in &summary.test_outbound_entries {
            all_test_outbound_entries.insert(sym.as_str(), entries.as_slice());
        }
    }

    let mut q_nodes: Vec<&QuotientNode> = Vec::with_capacity(total_q);
    let mut q_out: Vec<Vec<u32>> = vec![Vec::new(); total_q];
    let mut q_in: Vec<Vec<u32>> = vec![Vec::new(); total_q];
    let mut q_externally_live = vec![false; total_q];
    let mut q_test_callers: Vec<BTreeSet<String>> = vec![BTreeSet::new(); total_q];

    for (ridx, summary) in summaries.iter().enumerate() {
        let offset = repo_q_offset[ridx] as u32;
        for (local_idx, node) in summary.quotient_nodes.iter().enumerate() {
            q_nodes.push(node);
            let gid = offset as usize + local_idx;
            for caller in &node.local_test_callers {
                q_test_callers[gid].insert(caller.clone());
            }
        }
        for &(src, tgt) in &summary.quotient_edges {
            let g_src = offset + src;
            let g_tgt = offset + tgt;
            q_out[g_src as usize].push(g_tgt);
            q_in[g_tgt as usize].push(g_src);
        }
    }

    // Wire synthesized cross-repo edges into the compact quotient graph.
    for edge in cross_repo_edges {
        if !is_reaching_edge(edge) {
            continue;
        }
        let Some(&tgt_q) = inbound_map.get(edge.target_symbol.as_str()) else {
            continue;
        };
        let src_is_test = all_test_files.contains(edge.source_file.as_str())
            || all_test_symbols.contains(edge.source_symbol.as_str());
        if src_is_test {
            if let Some(entries) = all_test_outbound_entries.get(edge.source_symbol.as_str()) {
                for entry in *entries {
                    q_test_callers[tgt_q as usize].insert(entry.clone());
                }
            } else {
                q_test_callers[tgt_q as usize].insert(edge.source_symbol.clone());
            }
            continue;
        }
        let src = edge.source_symbol.as_str();
        if peeled_outbound.contains(src) {
            continue;
        }
        if let Some(&src_q) = outbound_map.get(src) {
            q_out[src_q as usize].push(tgt_q);
            q_in[tgt_q as usize].push(src_q);
        } else {
            // Source is either in `live_outbound` or an unknown/file/external symbol: live.
            let _ = live_outbound.contains(src);
            q_externally_live[tgt_q as usize] = true;
        }
    }

    for adj in &mut q_out {
        adj.sort_unstable();
        adj.dedup();
    }
    for adj in &mut q_in {
        adj.sort_unstable();
        adj.dedup();
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum GlobalFate {
        Live,
        PeeledDead,
        DeadCluster(usize),
    }

    let mut q_fate = vec![GlobalFate::Live; total_q];

    // Step 1: Global Kahn peeling on peelable quotient nodes.
    let mut in_deg: Vec<usize> = q_in.iter().map(Vec::len).collect();
    let mut peel_queue: VecDeque<u32> = VecDeque::new();
    for qid in 0..total_q {
        if q_nodes[qid].is_peelable && !q_externally_live[qid] && in_deg[qid] == 0 {
            q_fate[qid] = GlobalFate::PeeledDead;
            peel_queue.push_back(qid as u32);
        }
    }
    while let Some(u) = peel_queue.pop_front() {
        for &v in &q_out[u as usize] {
            if q_fate[v as usize] == GlobalFate::PeeledDead {
                continue;
            }
            in_deg[v as usize] = in_deg[v as usize].saturating_sub(1);
            if in_deg[v as usize] == 0
                && q_nodes[v as usize].is_peelable
                && !q_externally_live[v as usize]
            {
                q_fate[v as usize] = GlobalFate::PeeledDead;
                peel_queue.push_back(v);
            }
        }
    }

    // Step 2: Iterative Tarjan SCC over residual (non-peeled) quotient nodes.
    struct PendingGlobalCluster {
        size: usize,
        sample_members: Vec<String>,
        is_qualified: bool,
        module_private_proof: Option<String>,
        test_callers: BTreeSet<String>,
    }

    let mut pending_clusters: Vec<PendingGlobalCluster> = Vec::new();
    let mut res_id_of: Vec<u32> = vec![u32::MAX; total_q];
    let mut orig_q_of: Vec<u32> = Vec::new();
    for qid in 0..total_q {
        if q_fate[qid] != GlobalFate::PeeledDead {
            res_id_of[qid] = orig_q_of.len() as u32;
            orig_q_of.push(qid as u32);
        }
    }

    if !orig_q_of.is_empty() {
        let mut res_adj: Vec<Vec<u32>> = vec![Vec::new(); orig_q_of.len()];
        for (res_u, &orig_u) in orig_q_of.iter().enumerate() {
            for &orig_v in &q_out[orig_u as usize] {
                let res_v = res_id_of[orig_v as usize];
                if res_v != u32::MAX {
                    res_adj[res_u].push(res_v);
                }
            }
        }

        let global_comps = strongly_connected_components(&res_adj);
        let mut gcomp_of: Vec<u32> = vec![u32::MAX; orig_q_of.len()];
        for (cid, members) in global_comps.iter().enumerate() {
            for &m in members {
                gcomp_of[m as usize] = cid as u32;
            }
        }

        let mut gcomp_in: Vec<Vec<u32>> = vec![Vec::new(); global_comps.len()];
        for (res_u, neighbours) in res_adj.iter().enumerate() {
            let from = gcomp_of[res_u];
            for &res_v in neighbours {
                let into = gcomp_of[res_v as usize];
                if from != into {
                    gcomp_in[into as usize].push(from);
                }
            }
        }
        for inbound in &mut gcomp_in {
            inbound.sort_unstable();
            inbound.dedup();
        }

        let mut owner_cluster: Vec<Option<usize>> = vec![None; global_comps.len()];
        for cid in (0..global_comps.len()).rev() {
            let members = &global_comps[cid];
            if members
                .iter()
                .any(|&res_id| q_externally_live[orig_q_of[res_id as usize] as usize])
            {
                continue;
            }
            let inbound = &gcomp_in[cid];
            if inbound
                .iter()
                .any(|&from_c| owner_cluster[from_c as usize].is_none())
            {
                continue;
            }
            let is_cycle = members.len() > 1
                || members.first().is_some_and(|&res_id| {
                    let orig_q = orig_q_of[res_id as usize] as usize;
                    q_nodes[orig_q].is_local_cycle || res_adj[res_id as usize].contains(&res_id)
                });

            if is_cycle {
                let cluster_idx = pending_clusters.len();
                let mut size = 0usize;
                let mut sample_members = Vec::new();
                let mut qualified = false;
                let mut mp_proof: Option<String> = None;
                for &res_id in members {
                    let orig_q = orig_q_of[res_id as usize] as usize;
                    let node = q_nodes[orig_q];
                    size += node.size;
                    sample_members.extend(node.sample_members.iter().cloned());
                    qualified |= node.is_qualified;
                    if mp_proof.is_none() {
                        mp_proof = node.module_private_proof.clone();
                    }
                    q_fate[orig_q] = GlobalFate::DeadCluster(cluster_idx);
                }
                sample_members.sort();
                sample_members.dedup();
                sample_members.truncate(DEAD_CLUSTER_MEMBER_CAP);
                pending_clusters.push(PendingGlobalCluster {
                    size,
                    sample_members,
                    is_qualified: qualified,
                    module_private_proof: mp_proof,
                    test_callers: BTreeSet::new(),
                });
                owner_cluster[cid] = Some(cluster_idx);
            } else if !inbound.is_empty() {
                if let Some(owner_idx) = inbound
                    .iter()
                    .filter_map(|&from_c| owner_cluster[from_c as usize])
                    .min()
                {
                    let target = &mut pending_clusters[owner_idx];
                    for &res_id in members {
                        let orig_q = orig_q_of[res_id as usize] as usize;
                        let node = q_nodes[orig_q];
                        target.size += node.size;
                        target
                            .sample_members
                            .extend(node.sample_members.iter().cloned());
                        target.is_qualified |= node.is_qualified;
                        if target.module_private_proof.is_none() {
                            target.module_private_proof = node.module_private_proof.clone();
                        }
                        q_fate[orig_q] = GlobalFate::DeadCluster(owner_idx);
                    }
                    target.sample_members.sort();
                    target.sample_members.dedup();
                    target.sample_members.truncate(DEAD_CLUSTER_MEMBER_CAP);
                    owner_cluster[cid] = Some(owner_idx);
                }
            }
        }
    }

    // Step 3: Propagate test entry callers forward along dead-to-dead quotient edges.
    if total_q > 0 {
        let mut test_q: VecDeque<usize> = VecDeque::new();
        for qid in 0..total_q {
            if q_fate[qid] != GlobalFate::Live && !q_test_callers[qid].is_empty() {
                test_q.push_back(qid);
            }
        }
        while let Some(u) = test_q.pop_front() {
            let callers: Vec<String> = q_test_callers[u].iter().cloned().collect();
            for &v_u32 in &q_out[u] {
                let v = v_u32 as usize;
                if q_fate[v] == GlobalFate::Live {
                    continue;
                }
                let mut changed = false;
                for c in &callers {
                    if q_test_callers[v].insert(c.clone()) {
                        changed = true;
                    }
                }
                if changed {
                    test_q.push_back(v);
                }
            }
        }
        for qid in 0..total_q {
            if let GlobalFate::DeadCluster(cidx) = q_fate[qid] {
                pending_clusters[cidx]
                    .test_callers
                    .extend(q_test_callers[qid].iter().cloned());
            }
        }
    }

    // Step 4: Per-repo linear topological sweep over `sink_nodes` (already
    // ordered sources-before-sinks) and exact `unreachable_files` collection.
    let mut pending_unreachable: Vec<(String, Vec<usize>)> = Vec::new();
    for (ridx, summary) in summaries.iter().enumerate() {
        let offset = repo_q_offset[ridx];
        let mut sink_fate = vec![GlobalFate::Live; summary.sink_nodes.len()];
        let mut sink_test_callers: Vec<BTreeSet<String>> = summary
            .sink_nodes
            .iter()
            .map(|s| s.local_test_callers.iter().cloned().collect())
            .collect();

        for (sid, snode) in summary.sink_nodes.iter().enumerate() {
            let mut has_live_in = false;
            let mut has_non_peeled_in = false;
            let mut min_cluster_owner: Option<usize> = None;

            for &local_q in &snode.inbound_quotient {
                let gq = offset + local_q as usize;
                match q_fate[gq] {
                    GlobalFate::Live => {
                        has_live_in = true;
                        has_non_peeled_in = true;
                    }
                    GlobalFate::PeeledDead => {
                        sink_test_callers[sid].extend(q_test_callers[gq].iter().cloned());
                    }
                    GlobalFate::DeadCluster(cidx) => {
                        has_non_peeled_in = true;
                        min_cluster_owner = Some(match min_cluster_owner {
                            Some(cur) => cur.min(cidx),
                            None => cidx,
                        });
                        sink_test_callers[sid].extend(q_test_callers[gq].iter().cloned());
                    }
                }
            }
            for &prev_s in &snode.inbound_sink {
                let ps = prev_s as usize;
                match sink_fate[ps] {
                    GlobalFate::Live => {
                        has_live_in = true;
                        has_non_peeled_in = true;
                    }
                    GlobalFate::PeeledDead => {
                        let inherited: Vec<String> =
                            sink_test_callers[ps].iter().cloned().collect();
                        sink_test_callers[sid].extend(inherited);
                    }
                    GlobalFate::DeadCluster(cidx) => {
                        has_non_peeled_in = true;
                        min_cluster_owner = Some(match min_cluster_owner {
                            Some(cur) => cur.min(cidx),
                            None => cidx,
                        });
                        let inherited: Vec<String> =
                            sink_test_callers[ps].iter().cloned().collect();
                        sink_test_callers[sid].extend(inherited);
                    }
                }
            }

            if has_live_in {
                sink_fate[sid] = GlobalFate::Live;
                continue;
            }
            if !has_non_peeled_in && snode.is_peelable {
                sink_fate[sid] = GlobalFate::PeeledDead;
                continue;
            }
            if snode.is_local_cycle {
                let cluster_idx = pending_clusters.len();
                pending_clusters.push(PendingGlobalCluster {
                    size: snode.size,
                    sample_members: snode.sample_members.clone(),
                    is_qualified: snode.is_qualified,
                    module_private_proof: snode.module_private_proof.clone(),
                    test_callers: sink_test_callers[sid].clone(),
                });
                sink_fate[sid] = GlobalFate::DeadCluster(cluster_idx);
            } else if let Some(owner_idx) = min_cluster_owner {
                let target = &mut pending_clusters[owner_idx];
                target.size += snode.size;
                target
                    .sample_members
                    .extend(snode.sample_members.iter().cloned());
                target.sample_members.sort();
                target.sample_members.dedup();
                target.sample_members.truncate(DEAD_CLUSTER_MEMBER_CAP);
                target.is_qualified |= snode.is_qualified;
                if target.module_private_proof.is_none() {
                    target.module_private_proof = snode.module_private_proof.clone();
                }
                target
                    .test_callers
                    .extend(sink_test_callers[sid].iter().cloned());
                sink_fate[sid] = GlobalFate::DeadCluster(owner_idx);
            } else {
                sink_fate[sid] = GlobalFate::Live;
            }
        }

        // Resolve `unreachable_files` for this repository.
        for file in &summary.candidate_files {
            let mut all_dead = true;
            let mut cluster_indices: Vec<usize> = Vec::new();
            for dep in &file.deps {
                let fate = match *dep {
                    FileDeclDep::Quotient(local_q) => q_fate[offset + local_q as usize],
                    FileDeclDep::Sink(sid) => sink_fate[sid as usize],
                };
                match fate {
                    GlobalFate::Live => {
                        all_dead = false;
                        break;
                    }
                    GlobalFate::PeeledDead => {}
                    GlobalFate::DeadCluster(cidx) => cluster_indices.push(cidx),
                }
            }
            if all_dead {
                pending_unreachable.push((file.file_path.clone(), cluster_indices));
            }
        }
    }

    // Step 5: Assemble final `DeadClusterReport`s from global + local clusters.
    let mut found_tagged: Vec<(Option<usize>, DeadClusterReport)> = Vec::new();
    for summary in summaries {
        for cluster in &summary.local_dead_clusters {
            found_tagged.push((None, cluster.clone()));
        }
    }
    for (pending_idx, p) in pending_clusters.into_iter().enumerate() {
        let shown = p.size.min(DEAD_CLUSTER_MEMBER_CAP);
        let (confidence, reason) = if p.is_qualified {
            (
                DEAD_CLUSTER_QUALIFIED_CONFIDENCE,
                qualified_cluster_reason(p.size, shown),
            )
        } else if let Some(ref proof) = p.module_private_proof {
            (
                DEAD_CLUSTER_QUALIFIED_CONFIDENCE,
                module_private_cluster_reason(p.size, shown, proof),
            )
        } else {
            (DEAD_CLUSTER_CONFIDENCE, cluster_reason(p.size, shown))
        };
        let test_count = p.test_callers.len() as u32;
        let test_reach = if test_count > 0 {
            crate::TestReachability::TestedOnly
        } else {
            crate::TestReachability::Unreferenced
        };
        found_tagged.push((
            Some(pending_idx),
            DeadClusterReport {
                cluster_id: 0,
                members: p.sample_members.into_iter().take(shown).collect(),
                size: p.size,
                confidence,
                reason,
                test_reachability: Some(test_reach),
                test_caller_count: Some(test_count),
            },
        ));
    }

    found_tagged.sort_by(|(_, left), (_, right)| {
        right
            .size
            .cmp(&left.size)
            .then_with(|| left.members.cmp(&right.members))
    });
    let mut pending_cluster_meta: HashMap<usize, (u32, f32)> = HashMap::new();
    let mut found: Vec<DeadClusterReport> = Vec::with_capacity(found_tagged.len());
    for (idx, (pending_idx, mut cluster)) in found_tagged.into_iter().enumerate() {
        cluster.cluster_id = idx as u32;
        if let Some(pidx) = pending_idx {
            pending_cluster_meta.insert(pidx, (cluster.cluster_id, cluster.confidence));
        }
        found.push(cluster);
    }
    let truncated_clusters = found.len().saturating_sub(DEAD_CLUSTER_CAP);
    found.truncate(DEAD_CLUSTER_CAP);

    let mut unreachable_by_path: std::collections::BTreeMap<String, UnreachableFileEntry> =
        std::collections::BTreeMap::new();
    for (path, cluster_indices) in pending_unreachable {
        let mut best: Option<(f32, u32)> = None;
        for cidx in cluster_indices {
            if let Some(&(cid, conf)) = pending_cluster_meta.get(&cidx) {
                best = Some(match best {
                    None => (conf, cid),
                    Some((cur_conf, cur_cid)) => {
                        if conf < cur_conf || (conf == cur_conf && cid < cur_cid) {
                            (conf, cid)
                        } else {
                            (cur_conf, cur_cid)
                        }
                    }
                });
            }
        }
        let entry = match best {
            Some((confidence, cid)) => UnreachableFileEntry {
                path: path.clone(),
                confidence,
                cluster_id: Some(cid),
            },
            None => UnreachableFileEntry {
                path: path.clone(),
                confidence: DEAD_CLUSTER_CONFIDENCE,
                cluster_id: None,
            },
        };
        unreachable_by_path
            .entry(path)
            .and_modify(|existing| {
                if entry.confidence < existing.confidence
                    || (entry.confidence == existing.confidence
                        && entry.cluster_id < existing.cluster_id)
                {
                    *existing = entry.clone();
                }
            })
            .or_insert(entry);
    }
    let unreachable_files_detailed: Vec<UnreachableFileEntry> =
        unreachable_by_path.into_values().collect();
    let unreachable_files: Vec<String> = unreachable_files_detailed
        .iter()
        .map(|entry| entry.path.clone())
        .collect();

    DeadClusterScan {
        clusters: found,
        unreachable_files,
        unreachable_files_detailed,
        truncated_clusters,
        refused_oversized_graph: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The algorithm, on graphs small enough to reason about by hand.
    #[test]
    fn tarjan_finds_the_components() {
        // 0 -> 1 -> 2 -> 0  (one component), 3 -> 4 (two singletons)
        let adjacency = vec![vec![1], vec![2], vec![0], vec![4], vec![]];
        let mut sizes: Vec<usize> = strongly_connected_components(&adjacency)
            .into_iter()
            .map(|c| c.len())
            .collect();
        sizes.sort_unstable();
        assert_eq!(sizes, vec![1, 1, 3]);
    }

    /// A graph with no edges has one component per node, and no cycles.
    #[test]
    fn tarjan_on_an_edgeless_graph_finds_only_singletons() {
        let adjacency = vec![vec![], vec![], vec![]];
        let components = strongly_connected_components(&adjacency);
        assert_eq!(components.len(), 3);
        assert!(components.iter().all(|c| c.len() == 1));
    }

    /// A self-loop is a component of one, and the walk must terminate.
    #[test]
    fn tarjan_handles_a_self_loop() {
        let adjacency = vec![vec![0]];
        assert_eq!(strongly_connected_components(&adjacency), vec![vec![0]]);
    }

    /// The adversarial case, and the reason this is iterative.
    ///
    /// A 100,000-node cycle in a recursive Tarjan is 100,000 stack frames. The
    /// CLI builds with `panic = "abort"` and has no `catch_unwind` anywhere, so
    /// the failure would be a process death on input a user can write — a
    /// generated state machine or a mutually recursive parser reaches this
    /// shape. Ten times the size the plan asked for, to leave headroom.
    #[test]
    fn a_hundred_thousand_node_cycle_does_not_overflow_the_stack() {
        let n = 100_000usize;
        let adjacency: Vec<Vec<u32>> = (0..n).map(|i| vec![((i + 1) % n) as u32]).collect();
        let components = strongly_connected_components(&adjacency);
        assert_eq!(components.len(), 1);
        assert_eq!(components[0].len(), n);
    }

    /// A deep *chain* is the other stack shape: no cycle, maximum depth.
    #[test]
    fn a_hundred_thousand_node_chain_does_not_overflow_the_stack() {
        let n = 100_000usize;
        let adjacency: Vec<Vec<u32>> = (0..n)
            .map(|i| {
                if i + 1 < n {
                    vec![(i + 1) as u32]
                } else {
                    vec![]
                }
            })
            .collect();
        let components = strongly_connected_components(&adjacency);
        assert_eq!(components.len(), n, "a chain is n singletons");
    }

    #[test]
    fn resolved_unreachable_files_synthesizes_legacy_entries() {
        let legacy = DeadClusterScan {
            unreachable_files: vec!["src/legacy.py".to_string()],
            ..Default::default()
        };
        let resolved = legacy.resolved_unreachable_files();
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].path, "src/legacy.py");
        assert_eq!(resolved[0].confidence, DEAD_CLUSTER_CONFIDENCE);
        assert_eq!(resolved[0].cluster_id, None);
    }
}
