//! File-level community detection.
//!
//! N5: weighted Louvain modularity optimisation followed by a connectivity
//! post-pass, so every emitted community is guaranteed internally connected.
//! Connected components alone are not community detection — on a real import
//! graph they collapse to one giant component and R6's cohesion score becomes
//! meaningless. Louvain partitions *within* a component; the post-pass restores
//! the connectivity guarantee that Louvain does not itself provide.
//!
//! R4: every container is ordered and every tie broken by lowest index, so the
//! partition is byte-identical across runs. No wall-clock budget is used —
//! elapsed time is not reproducible, so termination is bounded by pass count
//! instead.

use crate::model::*;
use devmap_extract::model::*;
use devmap_extract::{PackageBoundary, PackageManifestSet};
use devmap_resolve::interned::ResolutionView;
use devmap_resolve::model::*;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Louvain aggregation levels. Each level strictly increases modularity or the
/// loop stops; the bound only guards pathological graphs.
const MAX_PASSES: usize = 20;
/// Local-moving sweeps within one level.
const MAX_LOCAL_ROUNDS: usize = 50;
/// Modularity gains below this are treated as noise rather than improvements,
/// so float jitter cannot flip a tie and break determinism.
const MIN_GAIN: f64 = 1e-12;
/// Bounded edge weight for edges touching a synthetic contract boundary node
/// (`contract:<path>`). Strictly positive so shared contracts connect
/// subsystems in the graph, yet small enough that internal subsystem edges
/// (weight 1.0 each) keep unrelated modules from collapsing into one cluster.
const CONTRACT_EDGE_WEIGHT: f64 = 0.25;

fn is_contract_node(path: &str) -> bool {
    path.starts_with(devmap_resolve::resolver::CONTRACT_NODE_PREFIX)
}
/// Minimum indexed file count inside one declared package before bounded
/// internal Louvain sub-clustering is emitted on its [`CommunityReport`].
const LARGE_PACKAGE_SUBCLUSTER_THRESHOLD: usize = 32;
/// Maximum internal sub-clusters retained per large package.
const SUB_CLUSTER_CAP: usize = 12;

/// Undirected weighted graph over dense node indices.
///
/// `adj[i][j]` (i != j) is the edge weight; `adj[i][i]` is self-loop weight,
/// which carries a community's internal edges through aggregation.
struct Graph {
    adj: Vec<BTreeMap<usize, f64>>,
}

impl Graph {
    /// Weighted degree. Self-loops contribute twice, per the standard
    /// modularity convention.
    fn degree(&self, node: usize) -> f64 {
        self.adj[node]
            .iter()
            .map(|(&j, &w)| if j == node { 2.0 * w } else { w })
            .sum()
    }

    fn total_degree(&self) -> f64 {
        (0..self.adj.len()).map(|i| self.degree(i)).sum()
    }
}

/// Communities, plus whether the partition is the one the search settled on.
///
/// Separate from `Vec<CommunityReport>` so a degraded run cannot be mistaken
/// for a clean one. `degraded` carries the reason rather than a bare flag,
/// because it is rendered into `AnalysisStatus::Partial` and a status a reader
/// cannot act on is barely better than no status.
pub struct CommunityDetection {
    pub communities: Vec<CommunityReport>,
    pub degraded: Option<String>,
}

pub fn detect_communities(
    extractions: &[Extraction],
    resolution: &ResolutionResult,
) -> CommunityDetection {
    detect_communities_with_packages(extractions, resolution, None)
}

/// Detect communities anchored to declared non-root package boundaries when
/// `packages` is supplied.
///
/// Every non-root package that owns at least one file becomes one primary
/// community (preventing single-crate / single-module fragmentation across
/// leaf directories). Packages at or above [`LARGE_PACKAGE_SUBCLUSTER_THRESHOLD`]
/// files run bounded Louvain sub-clustering on their induced subgraph to expose
/// internal structure without consuming extra top-level slots. Files outside
/// any non-root package fall back to standard Louvain + connectivity
/// partitioning on their induced subgraph.
pub fn detect_communities_with_packages(
    extractions: &[Extraction],
    resolution: &ResolutionResult,
    packages: Option<&PackageManifestSet>,
) -> CommunityDetection {
    detect_communities_with_packages_view(extractions, resolution, packages)
}

/// A file an extraction or an edge names.
struct FileNode<'a> {
    path: &'a str,
    is_test: bool,
    is_contract: bool,
    /// Whether it is a node of the community graph.
    named: bool,
}

/// Files numbered as they are met, so each path is classified once.
#[derive(Default)]
struct FileNumbers<'a> {
    nodes: Vec<FileNode<'a>>,
    number_of: HashMap<&'a str, usize>,
}

impl<'a> FileNumbers<'a> {
    fn number(&mut self, path: &'a str) -> usize {
        *self.number_of.entry(path).or_insert_with(|| {
            self.nodes.push(FileNode {
                path,
                is_test: devmap_extract::languages::is_test_path(path),
                is_contract: is_contract_node(path),
                named: false,
            });
            self.nodes.len() - 1
        })
    }
}

/// [`detect_communities_with_packages`] generalized over any [`ResolutionView`].
pub fn detect_communities_with_packages_view<R: ResolutionView>(
    extractions: &[Extraction],
    resolution: &R,
    packages: Option<&PackageManifestSet>,
) -> CommunityDetection {
    let mut files = FileNumbers::default();
    for ext in extractions {
        let file = files.number(&ext.file_path);
        files.nodes[file].named = !files.nodes[file].is_test;
    }
    let mut last: Option<(&str, usize)> = None;
    // The file pairs edges join, one entry per edge between two files.
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    for edge in resolution.edges_iter() {
        // Edges come in runs of one source file.
        let source = match last {
            Some((path, source)) if std::ptr::eq(path, edge.source_file) => source,
            _ => files.number(edge.source_file),
        };
        last = Some((edge.source_file, source));
        let target = if edge.target_file == edge.source_file {
            source
        } else {
            files.number(edge.target_file)
        };
        let nodes = &mut files.nodes;
        if nodes[source].is_test
            || nodes[target].is_test
            || (source == target && nodes[source].is_contract)
        {
            continue;
        }
        nodes[source].named = true;
        nodes[target].named = true;
        // Self-calls carry no partitioning information.
        if source != target {
            pairs.push((source, target));
        }
    }

    // Sorted node index; ordering is the determinism anchor for everything below.
    let nodes = files.nodes;
    let mut sorted: Vec<usize> = (0..nodes.len()).filter(|&n| nodes[n].named).collect();
    sorted.sort_unstable_by_key(|&n| nodes[n].path);
    let names: Vec<String> = sorted.iter().map(|&n| nodes[n].path.to_string()).collect();
    if names.is_empty() {
        // Nothing to partition is a complete answer, not a degraded one.
        return CommunityDetection {
            communities: Vec::new(),
            degraded: None,
        };
    }
    let index: BTreeMap<&str, usize> = names
        .iter()
        .enumerate()
        .map(|(i, n)| (n.as_str(), i))
        .collect();
    let mut rank = vec![0usize; nodes.len()];
    for (place, &node) in sorted.iter().enumerate() {
        rank[node] = place;
    }

    // Edge weight is call multiplicity: every resolved edge between two files
    // adds one, so heavily-coupled file pairs resist being split apart. A pair
    // with a contract node in it weighs the same however many edges it has.
    // Directed inbound callers are tracked alongside so `emit` can rank
    // cross-community boundary hubs independently of alphabetical member order.
    pairs.sort_unstable();
    let mut weights: BTreeMap<(usize, usize), f64> = BTreeMap::new();
    let mut inbound_callers: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); names.len()];
    for same in pairs.chunk_by(|a, b| a == b) {
        let (source, target) = same[0];
        let (s, t) = (rank[source], rank[target]);
        inbound_callers[t].insert(s);
        let weight = weights.entry((s.min(t), s.max(t))).or_insert(0.0);
        if nodes[source].is_contract || nodes[target].is_contract {
            *weight = CONTRACT_EDGE_WEIGHT;
        } else {
            *weight += same.len() as f64;
        }
    }

    let mut adj: Vec<BTreeMap<usize, f64>> = vec![BTreeMap::new(); names.len()];
    for (&(a, b), &w) in &weights {
        adj[a].insert(b, w);
        adj[b].insert(a, w);
    }
    let base = Graph { adj };

    let Some(pkg_set) = packages.filter(|set| set.has_non_root_packages()) else {
        let (partition, converged) = louvain(&base, MAX_PASSES, MAX_LOCAL_ROUNDS);
        let partition = split_disconnected(&base, &partition);
        return CommunityDetection {
            communities: emit(&names, &base, &inbound_callers, &partition),
            degraded: (!converged).then(|| {
                format!(
                    "community detection stopped at its iteration ceiling \
                     ({MAX_PASSES} passes / {MAX_LOCAL_ROUNDS} local rounds) before the \
                     partition settled; communities are best-effort"
                )
            }),
        };
    };

    let mut owned: BTreeMap<String, (&PackageBoundary, Vec<usize>)> = BTreeMap::new();
    let mut unowned: Vec<usize> = Vec::new();
    for (node_id, path) in names.iter().enumerate() {
        if let Some(pkg) = pkg_set.owner_of(path) {
            owned
                .entry(pkg.package_id.clone())
                .or_insert_with(|| (pkg, Vec::new()))
                .1
                .push(node_id);
        } else {
            unowned.push(node_id);
        }
    }

    let mut all_converged = true;
    let mut reports: Vec<CommunityReport> = Vec::new();

    for (pkg, node_ids) in owned.into_values() {
        let members: Vec<String> = node_ids.iter().map(|&id| names[id].clone()).collect();
        let ids: BTreeSet<usize> = node_ids.iter().copied().collect();
        let cohesion_score = compute_cohesion(&base, &ids);

        let sub_clusters = if node_ids.len() >= LARGE_PACKAGE_SUBCLUSTER_THRESHOLD {
            let sub_graph = induced_subgraph(&base, &node_ids);
            let (sub_part, sub_converged) = louvain(&sub_graph, MAX_PASSES, MAX_LOCAL_ROUNDS);
            all_converged &= sub_converged;
            let sub_part = split_disconnected(&sub_graph, &sub_part);
            build_sub_clusters(&names, &node_ids, &sub_graph, &sub_part)
        } else {
            Vec::new()
        };

        reports.push(CommunityReport {
            community_id: 0,
            name: pkg.name.clone(),
            members,
            cohesion_score,
            package_root: Some(pkg.root_dir.clone()),
            package_id: Some(pkg.package_id.clone()),
            ecosystem: Some(pkg.ecosystem.clone()),
            sub_clusters,
            dominant_area: None,
            member_centrality: Vec::new(),
        });
    }

    if !unowned.is_empty() {
        let sub_graph = induced_subgraph(&base, &unowned);
        let (sub_part, sub_converged) = louvain(&sub_graph, MAX_PASSES, MAX_LOCAL_ROUNDS);
        all_converged &= sub_converged;
        let sub_part = split_disconnected(&sub_graph, &sub_part);

        let mut grouped: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for (local_idx, &comm) in sub_part.iter().enumerate() {
            grouped.entry(comm).or_default().push(unowned[local_idx]);
        }
        for group_nodes in grouped.into_values() {
            let members: Vec<String> = group_nodes.iter().map(|&id| names[id].clone()).collect();
            let ids: BTreeSet<usize> = group_nodes.iter().copied().collect();
            let cohesion_score = compute_cohesion(&base, &ids);
            reports.push(CommunityReport {
                community_id: 0,
                name: String::new(),
                members,
                cohesion_score,
                package_root: None,
                package_id: None,
                ecosystem: None,
                sub_clusters: Vec::new(),
                dominant_area: None,
                member_centrality: Vec::new(),
            });
        }
    }

    // Deterministic canonical ordering across all communities (R4).
    reports.sort_by(|a, b| {
        a.members
            .cmp(&b.members)
            .then_with(|| a.package_id.cmp(&b.package_id))
            .then_with(|| a.name.cmp(&b.name))
    });
    for (i, report) in reports.iter_mut().enumerate() {
        let id = (i + 1) as u32;
        report.community_id = id;
        if report.name.is_empty() {
            report.name = format!("community-{id}");
        }
        let ids: BTreeSet<usize> = report
            .members
            .iter()
            .filter_map(|m| index.get(m.as_str()).copied())
            .collect();
        report.dominant_area = dominant_directory_area(&report.members);
        report.member_centrality =
            rank_member_centrality(&report.members, &ids, &index, &base, &inbound_callers);
    }

    CommunityDetection {
        communities: reports,
        degraded: (!all_converged).then(|| {
            format!(
                "community detection stopped at its iteration ceiling \
                 ({MAX_PASSES} passes / {MAX_LOCAL_ROUNDS} local rounds) before the \
                 partition settled; communities are best-effort"
            )
        }),
    }
}

fn induced_subgraph(base: &Graph, nodes: &[usize]) -> Graph {
    let mut local_index: BTreeMap<usize, usize> = BTreeMap::new();
    for (local, &global) in nodes.iter().enumerate() {
        local_index.insert(global, local);
    }
    let mut adj: Vec<BTreeMap<usize, f64>> = vec![BTreeMap::new(); nodes.len()];
    for (local_a, &global_a) in nodes.iter().enumerate() {
        for (&global_b, &w) in &base.adj[global_a] {
            if let Some(&local_b) = local_index.get(&global_b) {
                if local_a != local_b {
                    adj[local_a].insert(local_b, w);
                }
            }
        }
    }
    Graph { adj }
}

fn compute_cohesion(graph: &Graph, ids: &BTreeSet<usize>) -> f32 {
    let mut internal = 0.0f64;
    let mut external = 0.0f64;
    for &node in ids {
        for (&other, &w) in &graph.adj[node] {
            if other == node {
                continue;
            }
            if ids.contains(&other) {
                internal += w;
            } else {
                external += w;
            }
        }
    }
    internal /= 2.0;
    let denominator = internal + external;
    if denominator > 0.0 {
        ((internal / denominator) as f32).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn common_parent_area(members: &[String]) -> String {
    let parents: Vec<Vec<&str>> = members
        .iter()
        .map(|path| {
            let parent = path.rsplit_once('/').map_or("", |(dir, _)| dir);
            if parent.is_empty() {
                Vec::new()
            } else {
                parent.split('/').collect()
            }
        })
        .collect();
    let Some(first) = parents.first() else {
        return ".".to_string();
    };
    let mut shared = first.clone();
    for parts in parents.iter().skip(1) {
        let n = shared
            .iter()
            .zip(parts.iter())
            .take_while(|(a, b)| a == b)
            .count();
        shared.truncate(n);
        if shared.is_empty() {
            return ".".to_string();
        }
    }
    if shared.is_empty() {
        ".".to_string()
    } else {
        shared.join("/")
    }
}

fn build_sub_clusters(
    names: &[String],
    node_ids: &[usize],
    sub_graph: &Graph,
    sub_part: &[usize],
) -> Vec<SubClusterReport> {
    let mut grouped: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (local_idx, &comm) in sub_part.iter().enumerate() {
        grouped.entry(comm).or_default().push(local_idx);
    }
    let mut clusters: Vec<SubClusterReport> = grouped
        .into_values()
        .filter(|locals| locals.len() >= 2)
        .map(|locals| {
            let members: Vec<String> = locals
                .iter()
                .map(|&local| names[node_ids[local]].clone())
                .collect();
            let local_set: BTreeSet<usize> = locals.into_iter().collect();
            let cohesion_score = compute_cohesion(sub_graph, &local_set);
            let area = common_parent_area(&members);
            SubClusterReport {
                name: String::new(),
                area,
                members,
                cohesion_score,
            }
        })
        .collect();
    clusters.sort_by(|a, b| {
        b.members
            .len()
            .cmp(&a.members.len())
            .then_with(|| a.area.cmp(&b.area))
            .then_with(|| a.members.cmp(&b.members))
    });
    clusters.truncate(SUB_CLUSTER_CAP);
    for (idx, cluster) in clusters.iter_mut().enumerate() {
        cluster.name = format!("subcluster-{}", idx + 1);
    }
    clusters
}

/// Multi-level Louvain. Returns a community label per node of `graph`, and
/// whether the search converged rather than being stopped by a ceiling.
///
/// Both `MAX_PASSES` and `MAX_LOCAL_ROUNDS` guard pathological graphs, and the
/// comment on them has always said so. That is a claim about how often the
/// ceiling is reached, not a reason to make reaching it invisible: an exhausted
/// search returns a `Vec<usize>` identical in type and shape to a converged
/// one, so every consumer reads a best-effort partition as the answer. This is
/// the Class A shape from `PLAN.md` §3.1 — ran-and-settled and stopped-early
/// must not be indistinguishable in the return value.
///
/// The ceilings are parameters rather than reads of the constants so the
/// exhaustion path is reachable from a test. A property that cannot be
/// exercised is a property nobody has checked — which is how this one came to
/// be unreported in the first place.
fn louvain(graph: &Graph, max_passes: usize, max_local_rounds: usize) -> (Vec<usize>, bool) {
    let n = graph.adj.len();
    // Every node in its own community is already optimal when there are no
    // edges to trade off, and the modularity denominator would be zero. That
    // is a converged answer, not a degraded one.
    let total = graph.total_degree();
    if total <= 0.0 {
        return ((0..n).collect(), true);
    }

    // Maps original nodes to communities of the current (possibly aggregated)
    // level; rewritten after each aggregation.
    let mut labels: Vec<usize> = (0..n).collect();
    let mut level = Graph {
        adj: graph.adj.clone(),
    };

    // Converged unless a ceiling says otherwise. A level whose local sweep hit
    // `MAX_LOCAL_ROUNDS` degrades the whole result, even if the outer loop then
    // stops cleanly — the partition it aggregated from was already best-effort.
    let mut converged = false;
    let mut local_converged = true;
    for _ in 0..max_passes {
        let (local, settled) = local_moving(&level, total, max_local_rounds);
        local_converged &= settled;
        let (compact, count) = compact_labels(&local);
        // No node changed community: further aggregation cannot help.
        if count == level.adj.len() {
            converged = true;
            break;
        }
        for label in labels.iter_mut() {
            *label = compact[*label];
        }
        level = aggregate(&level, &compact, count);
    }

    let (labels, _) = compact_labels(&labels);
    (labels, converged && local_converged)
}

/// Phase 1: move nodes to the neighbouring community with the best modularity
/// gain until nothing moves.
/// Returns the partition and whether the sweep settled before the ceiling.
fn local_moving(graph: &Graph, total_degree: f64, max_rounds: usize) -> (Vec<usize>, bool) {
    let n = graph.adj.len();
    let mut community: Vec<usize> = (0..n).collect();
    let degree: Vec<f64> = (0..n).map(|i| graph.degree(i)).collect();
    let mut sigma_tot: Vec<f64> = degree.clone();

    for _ in 0..max_rounds {
        let mut moved = false;
        // Ascending node order — the tie-break anchor (R4).
        for node in 0..n {
            let current = community[node];
            sigma_tot[current] -= degree[node];

            // Weight from `node` into each candidate community.
            let mut incident: BTreeMap<usize, f64> = BTreeMap::new();
            for (&other, &w) in &graph.adj[node] {
                if other == node {
                    continue;
                }
                *incident.entry(community[other]).or_insert(0.0) += w;
            }

            let gain = |c: usize| -> f64 {
                incident.get(&c).copied().unwrap_or(0.0)
                    - sigma_tot[c] * degree[node] / total_degree
            };

            let mut best = current;
            let mut best_gain = gain(current);
            // BTreeMap iterates ascending, and only a strictly greater gain
            // displaces the incumbent, so ties resolve to the lowest id.
            for &candidate in incident.keys() {
                let g = gain(candidate);
                if g > best_gain + MIN_GAIN {
                    best_gain = g;
                    best = candidate;
                }
            }

            sigma_tot[best] += degree[node];
            if best != current {
                community[node] = best;
                moved = true;
            }
        }
        if !moved {
            // Settled: no node improved modularity by moving.
            return (community, true);
        }
    }

    // The ceiling stopped the sweep while nodes were still moving. The
    // partition is the best so far, not the one the algorithm converged to,
    // and the caller has to be able to tell those apart.
    (community, false)
}

/// Renumber sparse labels to `0..count` in ascending order of first appearance.
fn compact_labels(labels: &[usize]) -> (Vec<usize>, usize) {
    let mut mapping: BTreeMap<usize, usize> = BTreeMap::new();
    let mut out = Vec::with_capacity(labels.len());
    for &label in labels {
        let next = mapping.len();
        let id = *mapping.entry(label).or_insert(next);
        out.push(id);
    }
    let count = mapping.len();
    (out, count)
}

/// Phase 2: collapse each community into a single node. Intra-community edges
/// become self-loop weight so the next level still sees them.
fn aggregate(graph: &Graph, community: &[usize], count: usize) -> Graph {
    let mut adj: Vec<BTreeMap<usize, f64>> = vec![BTreeMap::new(); count];
    for node in 0..graph.adj.len() {
        let cn = community[node];
        for (&other, &w) in &graph.adj[node] {
            if other == node {
                *adj[cn].entry(cn).or_insert(0.0) += w; // Self-loop carries over as-is.
                continue;
            }
            if other < node {
                continue; // Visit each undirected pair once.
            }
            let co = community[other];
            if co == cn {
                *adj[cn].entry(cn).or_insert(0.0) += w; // Now internal.
            } else {
                *adj[cn].entry(co).or_insert(0.0) += w;
                *adj[co].entry(cn).or_insert(0.0) += w;
            }
        }
    }
    Graph { adj }
}

/// N5's guarantee. Louvain can leave a community internally disconnected;
/// split any such community into its connected parts so the promise the
/// caller relies on actually holds.
fn split_disconnected(graph: &Graph, community: &[usize]) -> Vec<usize> {
    let n = community.len();
    let mut members: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (node, &c) in community.iter().enumerate() {
        members.entry(c).or_default().push(node);
    }

    let mut out = vec![usize::MAX; n];
    let mut next = 0usize;
    for group in members.values() {
        let group_set: BTreeSet<usize> = group.iter().copied().collect();
        let mut seen: BTreeSet<usize> = BTreeSet::new();
        for &start in group {
            if seen.contains(&start) {
                continue;
            }
            // BFS restricted to this community.
            let mut queue = vec![start];
            seen.insert(start);
            while let Some(curr) = queue.pop() {
                out[curr] = next;
                for &other in graph.adj[curr].keys() {
                    if other != curr && group_set.contains(&other) && seen.insert(other) {
                        queue.push(other);
                    }
                }
            }
            next += 1;
        }
    }
    out
}

/// Parent directory of a repo-relative path, or `None` for repository-root files.
fn member_directory(path: &str) -> Option<String> {
    let normalized = path.replace('\\', "/");
    let (dir, _) = normalized.rsplit_once('/')?;
    if dir.is_empty() || dir == "." {
        None
    } else {
        Some(dir.to_string())
    }
}

/// Dominant directory area for a community, preferring production files over
/// test files when any production files are present. Ties break lexicographically.
fn dominant_directory_area(members: &[String]) -> Option<String> {
    let prod: Vec<&String> = members
        .iter()
        .filter(|path| !devmap_extract::languages::is_test_path(path))
        .collect();
    let pool: Vec<&String> = if prod.is_empty() {
        members.iter().collect()
    } else {
        prod
    };
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for path in pool {
        if let Some(dir) = member_directory(path) {
            *counts.entry(dir).or_insert(0) += 1;
        }
    }
    counts
        .into_iter()
        .max_by(|(dir_a, count_a), (dir_b, count_b)| {
            count_a.cmp(count_b).then_with(|| dir_b.cmp(dir_a))
        })
        .map(|(dir, _)| dir)
}

/// Members ranked by architectural centrality: cross-community inbound degree
/// descending, then internal degree descending, then path ascending, so a
/// boundary hub ranks first however its name sorts.
fn rank_member_centrality(
    members: &[String],
    ids: &BTreeSet<usize>,
    index: &BTreeMap<&str, usize>,
    graph: &Graph,
    inbound_callers: &[BTreeSet<usize>],
) -> Vec<CommunityMemberCentrality> {
    let mut ranked: Vec<CommunityMemberCentrality> = Vec::with_capacity(members.len());
    for path in members {
        let Some(&node) = index.get(path.as_str()) else {
            continue;
        };
        let internal_degree = graph.adj[node]
            .keys()
            .filter(|&&other| other != node && ids.contains(&other))
            .count() as u32;
        let cross_community_inbound_degree = inbound_callers
            .get(node)
            .map(|callers| {
                callers
                    .iter()
                    .filter(|caller| !ids.contains(caller))
                    .count() as u32
            })
            .unwrap_or(0);
        ranked.push(CommunityMemberCentrality {
            path: path.clone(),
            internal_degree,
            cross_community_inbound_degree,
        });
    }
    ranked.sort_by(|a, b| {
        b.cross_community_inbound_degree
            .cmp(&a.cross_community_inbound_degree)
            .then_with(|| b.internal_degree.cmp(&a.internal_degree))
            .then_with(|| a.path.cmp(&b.path))
    });
    ranked
}

/// Build reports, ordered by first member path so ids are stable (R4).
fn emit(
    names: &[String],
    graph: &Graph,
    inbound_callers: &[BTreeSet<usize>],
    community: &[usize],
) -> Vec<CommunityReport> {
    let mut grouped: BTreeMap<usize, BTreeSet<String>> = BTreeMap::new();
    for (node, &c) in community.iter().enumerate() {
        grouped.entry(c).or_default().insert(names[node].clone());
    }

    let index: BTreeMap<&str, usize> = names
        .iter()
        .enumerate()
        .map(|(i, n)| (n.as_str(), i))
        .collect();

    let mut ordered: Vec<Vec<String>> = grouped
        .into_values()
        .map(|m| m.into_iter().collect())
        .collect();
    ordered.sort();

    ordered
        .into_iter()
        .enumerate()
        .map(|(i, members)| {
            let ids: BTreeSet<usize> = members
                .iter()
                .filter_map(|m| index.get(m.as_str()).copied())
                .collect();

            // R6: cohesion is the share of incident weight that stays inside the
            // community. 1.0 means nothing leaves; 0.0 means everything does.
            // Isolated files have no incident weight and score 0.0 rather than a
            // flattering 1.0 — an unmeasurable value must not read as a perfect one.
            let mut internal = 0.0f64;
            let mut external = 0.0f64;
            for path in &members {
                let Some(&node) = index.get(path.as_str()) else {
                    continue;
                };
                for (&other, &w) in &graph.adj[node] {
                    if other == node {
                        continue;
                    }
                    if ids.contains(&other) {
                        internal += w; // Counted from both endpoints.
                    } else {
                        external += w;
                    }
                }
            }
            let member_centrality =
                rank_member_centrality(&members, &ids, &index, graph, inbound_callers);
            internal /= 2.0;
            let denominator = internal + external;
            let cohesion_score = if denominator > 0.0 {
                (internal / denominator) as f32
            } else {
                0.0
            };

            let dominant_area = dominant_directory_area(&members);
            let id = (i + 1) as u32;
            CommunityReport {
                community_id: id,
                name: format!("community-{}", id),
                members,
                cohesion_score: cohesion_score.clamp(0.0, 1.0),
                dominant_area,
                member_centrality,
                package_root: None,
                package_id: None,
                ecosystem: None,
                sub_clusters: Vec::new(),
            }
        })
        .collect()
}

#[cfg(test)]
mod ceiling_tests {
    use super::*;

    /// A ring: every node has two equal-weight neighbours, so no single move
    /// ever produces a strictly better modularity than any other and the sweep
    /// keeps finding work. Large enough that one pass cannot settle it.
    fn ring(n: usize) -> Graph {
        let mut adj: Vec<BTreeMap<usize, f64>> = vec![BTreeMap::new(); n];
        for i in 0..n {
            let j = (i + 1) % n;
            adj[i].insert(j, 1.0);
            adj[j].insert(i, 1.0);
        }
        Graph { adj }
    }

    /// An exhausted search reports itself as unconverged. (Class A)
    ///
    /// Before the ceilings became parameters this path was unreachable from a
    /// test, which is precisely why it went unreported in production: `louvain`
    /// returned a `Vec<usize>` identical in type and shape whether it settled
    /// or ran out of passes.
    #[test]
    fn a_ceiling_stopped_search_does_not_claim_convergence() {
        let graph = ring(64);
        // One pass and one local round cannot settle a 64-node ring.
        let (labels, converged) = louvain(&graph, 1, 1);
        assert_eq!(labels.len(), 64, "a partition is still returned");
        assert!(
            !converged,
            "the search was stopped by the ceiling and must not report convergence"
        );
    }

    /// The flag is not simply always false — that would be equally useless.
    #[test]
    fn a_settled_search_reports_convergence() {
        // Two disconnected pairs settle immediately.
        let mut adj: Vec<BTreeMap<usize, f64>> = vec![BTreeMap::new(); 4];
        adj[0].insert(1, 1.0);
        adj[1].insert(0, 1.0);
        adj[2].insert(3, 1.0);
        adj[3].insert(2, 1.0);
        let (_, converged) = louvain(&Graph { adj }, MAX_PASSES, MAX_LOCAL_ROUNDS);
        assert!(
            converged,
            "a trivially separable graph settles well inside the ceilings"
        );
    }

    /// A graph with no edges is converged, not degraded.
    #[test]
    fn an_edgeless_graph_is_converged() {
        let graph = Graph {
            adj: vec![BTreeMap::new(); 3],
        };
        let (labels, converged) = louvain(&graph, MAX_PASSES, MAX_LOCAL_ROUNDS);
        assert_eq!(labels.len(), 3);
        assert!(converged, "nothing to optimise is a complete answer");
    }

    fn extraction_for(path: &str) -> Extraction {
        serde_json::from_value(serde_json::json!({
            "file_path": path,
            "language": "rust",
            "content_hash": 0,
            "parse_outcome": "Clean",
            "symbols": [],
            "imports": [],
            "calls": []
        }))
        .expect("minimal extraction")
    }

    fn call_edge(source: &str, target: &str) -> ResolvedEdge {
        ResolvedEdge {
            source_file: source.to_string(),
            target_file: target.to_string(),
            source_symbol: format!("{source}::f"),
            target_symbol: format!("{target}::g"),
            edge_kind: EdgeKind::Calls,
            confidence: Confidence::DETERMINISTIC,
            resolution: None,
            details: None,
            evidence: None,
            access_mode: None,
        }
    }

    fn resolution_with_edges(edges: Vec<ResolvedEdge>) -> ResolutionResult {
        ResolutionResult {
            edges,
            receiver_types: BTreeMap::new(),
            reexport_chains: BTreeMap::new(),
            unresolved: Vec::new(),
        }
    }

    #[test]
    fn detect_communities_excludes_canonical_and_plural_test_paths() {
        let extractions = vec![
            extraction_for("src/auth/login.rs"),
            extraction_for("src/auth/session.rs"),
            extraction_for("src/billing/invoice.rs"),
            extraction_for("src/billing/ledger.rs"),
            extraction_for("tests/integration.rs"),
            extraction_for("src/auth/login_tests.rs"),
            extraction_for("src/billing/invoice.tests.ts"),
            extraction_for("src/billing/ledger-tests.js"),
        ];
        let resolution = resolution_with_edges(vec![
            // Real production edges within two separate subsystems.
            call_edge("src/auth/login.rs", "src/auth/session.rs"),
            call_edge("src/billing/invoice.rs", "src/billing/ledger.rs"),
            // Test files bridging both subsystems — must not enter the graph.
            call_edge("tests/integration.rs", "src/auth/login.rs"),
            call_edge("tests/integration.rs", "src/billing/invoice.rs"),
            call_edge("src/auth/login_tests.rs", "src/auth/login.rs"),
            call_edge("src/billing/invoice.tests.ts", "src/billing/invoice.rs"),
            call_edge("src/billing/ledger-tests.js", "src/billing/ledger.rs"),
        ]);

        let result = detect_communities(&extractions, &resolution);
        assert!(result.degraded.is_none());
        let all_members: Vec<&str> = result
            .communities
            .iter()
            .flat_map(|c| c.members.iter().map(String::as_str))
            .collect();
        assert!(
            all_members
                .iter()
                .all(|m| !devmap_extract::languages::is_test_path(m)),
            "test files leaked into communities: {all_members:?}"
        );
        assert_eq!(result.communities.len(), 2);
        assert_eq!(
            result.communities[0].members,
            vec![
                "src/auth/login.rs".to_string(),
                "src/auth/session.rs".to_string()
            ]
        );
        assert_eq!(
            result.communities[1].members,
            vec![
                "src/billing/invoice.rs".to_string(),
                "src/billing/ledger.rs".to_string()
            ]
        );
    }

    #[test]
    fn detect_communities_on_test_only_corpus_returns_empty() {
        let extractions = vec![
            extraction_for("tests/it.rs"),
            extraction_for("src/foo_tests.rs"),
        ];
        let resolution = resolution_with_edges(vec![call_edge("tests/it.rs", "src/foo_tests.rs")]);
        let result = detect_communities(&extractions, &resolution);
        assert!(result.communities.is_empty());
        assert!(result.degraded.is_none());
    }

    #[cfg(feature = "parse")]
    #[test]
    fn contract_edges_have_bounded_weight_and_preserve_distinct_subsystems() {
        use std::sync::Arc;

        let go_files = ["go/a.go", "go/b.go", "go/c.go", "go/d.go"];
        let rust_files = ["rust/a.rs", "rust/b.rs", "rust/c.rs", "rust/d.rs"];
        let extractions: Vec<Extraction> = go_files
            .iter()
            .map(|p| devmap_extract::extract_file(p, "package go_pkg\n"))
            .chain(
                rust_files
                    .iter()
                    .map(|p| devmap_extract::extract_file(p, "pub fn f() {}\n")),
            )
            .collect();

        let mut edges = Vec::new();
        for clique in [&go_files, &rust_files] {
            for i in 0..clique.len() {
                for j in (i + 1)..clique.len() {
                    edges.push(ResolvedEdge::resolved(
                        clique[i].to_string(),
                        clique[j].to_string(),
                        clique[i].to_string(),
                        clique[j].to_string(),
                        EdgeKind::Imports,
                        Arc::new(Resolution::SamePackage {
                            target_symbol: clique[j].to_string(),
                            target_file: clique[j].to_string(),
                            package_name: "pkg".to_string(),
                        }),
                        None,
                    ));
                }
            }
        }
        let contract = "contract:protocols/example/wire.v1.json".to_string();
        for consumer in ["go/a.go", "rust/a.rs"] {
            edges.push(ResolvedEdge::resolved(
                consumer.to_string(),
                contract.clone(),
                consumer.to_string(),
                contract.clone(),
                EdgeKind::DependsOn,
                Arc::new(Resolution::Structural {
                    target_symbol: contract.clone(),
                    target_file: contract.clone(),
                }),
                None,
            ));
        }

        let resolution = ResolutionResult {
            edges,
            receiver_types: BTreeMap::new(),
            reexport_chains: BTreeMap::new(),
            unresolved: Vec::new(),
        };
        let detected = detect_communities(&extractions, &resolution);
        assert!(detected.degraded.is_none());
        assert!(
            detected.communities.len() >= 2,
            "bounded contract edge weight should not collapse distinct cliques: {:?}",
            detected.communities
        );
    }

    #[test]
    fn emit_ranks_cross_community_hubs_and_dominant_area_independently_of_alphabetical_order() {
        // Community 0 has an alphabetically first test file (`a_tests/test_helper.rs`),
        // a middle internal helper (`lib/src/alpha.rs`), and a late-alphabet boundary
        // hub (`lib/src/zebra_api.rs`) called from two files in Community 1.
        let names = vec![
            "a_tests/test_helper.rs".to_string(),
            "app/src/caller_one.rs".to_string(),
            "app/src/caller_two.rs".to_string(),
            "lib/src/alpha.rs".to_string(),
            "lib/src/zebra_api.rs".to_string(),
        ];
        // Community 0: indices 0, 3, 4; Community 1: indices 1, 2.
        let community = vec![0, 1, 1, 0, 0];
        let mut adj: Vec<BTreeMap<usize, f64>> = vec![BTreeMap::new(); names.len()];
        // Internal edges inside Community 0: alpha <-> zebra_api, test_helper <-> alpha.
        adj[3].insert(4, 1.0);
        adj[4].insert(3, 1.0);
        adj[0].insert(3, 1.0);
        adj[3].insert(0, 1.0);
        // Internal edge inside Community 1: caller_one <-> caller_two.
        adj[1].insert(2, 1.0);
        adj[2].insert(1, 1.0);
        // Cross-community edges: caller_one -> zebra_api, caller_two -> zebra_api.
        adj[1].insert(4, 1.0);
        adj[4].insert(1, 1.0);
        adj[2].insert(4, 1.0);
        adj[4].insert(2, 1.0);
        let graph = Graph { adj };

        let mut inbound_callers: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); names.len()];
        inbound_callers[4].insert(1);
        inbound_callers[4].insert(2);
        inbound_callers[4].insert(3); // internal caller (must not count as cross-community)

        let reports = emit(&names, &graph, &inbound_callers, &community);
        assert_eq!(reports.len(), 2);

        let lib_comm = reports
            .iter()
            .find(|c| c.members.iter().any(|m| m == "lib/src/zebra_api.rs"))
            .expect("library community present");
        // Alphabetical first member is a test file, but dominant_area picks production `lib/src`.
        assert_eq!(lib_comm.members[0], "a_tests/test_helper.rs");
        assert_eq!(lib_comm.dominant_area.as_deref(), Some("lib/src"));

        // `zebra_api.rs` ranks first despite sorting last alphabetically because it has
        // 2 cross-community inbound callers; `alpha.rs` ranks second by internal_degree (2 vs 1).
        assert_eq!(
            lib_comm.member_centrality,
            vec![
                CommunityMemberCentrality {
                    path: "lib/src/zebra_api.rs".to_string(),
                    internal_degree: 1,
                    cross_community_inbound_degree: 2,
                },
                CommunityMemberCentrality {
                    path: "lib/src/alpha.rs".to_string(),
                    internal_degree: 2,
                    cross_community_inbound_degree: 0,
                },
                CommunityMemberCentrality {
                    path: "a_tests/test_helper.rs".to_string(),
                    internal_degree: 1,
                    cross_community_inbound_degree: 0,
                },
            ]
        );
    }

    #[test]
    fn dominant_directory_area_breaks_ties_lexicographically() {
        let members = vec![
            "z_pkg/one.rs".to_string(),
            "a_pkg/one.rs".to_string(),
            "tests/t1.rs".to_string(),
            "tests/t2.rs".to_string(),
            "tests/t3.rs".to_string(),
        ];
        // Test directory has 3 files, but production directories win; tie between
        // `a_pkg` and `z_pkg` breaks lexicographically to `a_pkg`.
        assert_eq!(dominant_directory_area(&members).as_deref(), Some("a_pkg"));
    }
}
