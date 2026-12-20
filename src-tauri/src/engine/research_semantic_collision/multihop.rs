// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Bounded multi-hop CSR blast-radius intersection with deterministic symbol
//! attribution and shortest edge-path reconstruction.

use super::devmap_ast::{call_devmap_semantic_conflicts, DevmapAstVerification};
use super::{require_runtime_flag, SemanticCollisionError};
use devmap_query::RoaringBitmap;
use devmap_store::IncrementalDigestEngine;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;
use std::time::Duration;

/// Default maximum hop depth for transitive CSR collision traversal.
pub const DEFAULT_MAX_HOPS: usize = 3;
/// Default cap on visited nodes per worktree multi-source BFS to bound CPU/RAM.
pub const DEFAULT_MAX_VISITED_PER_WORKTREE: usize = 2_048;
/// Default maximum reconstructed edge paths stored per colliding worktree pair.
pub const DEFAULT_MAX_PATHS_PER_PAIR: usize = 16;

/// Configuration for Study 009 multi-hop semantic collision prediction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MultiHopConfig {
    /// Maximum directed hops to traverse (`1..=6`, default 3).
    pub max_hops: usize,
    /// Cap on nodes visited per worktree BFS to prevent hub blowup.
    pub max_visited_per_worktree: usize,
    /// Maximum reconstructed paths recorded per pair.
    pub max_paths_per_pair: usize,
    /// When true and `repo` is provided, optionally delegates colliding branch
    /// pairs to `devmap_semantic_conflicts` via `devmap::serve::call_mcp_tool`.
    pub enable_devmap_mcp: bool,
    /// Timeout budget in milliseconds for each DevMap MCP call.
    pub devmap_mcp_timeout_ms: u64,
}

impl Default for MultiHopConfig {
    fn default() -> Self {
        Self {
            max_hops: DEFAULT_MAX_HOPS,
            max_visited_per_worktree: DEFAULT_MAX_VISITED_PER_WORKTREE,
            max_paths_per_pair: DEFAULT_MAX_PATHS_PER_PAIR,
            enable_devmap_mcp: false,
            devmap_mcp_timeout_ms: 250,
        }
    }
}

/// Human-readable symbol metadata mapped to a CSR node ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymbolMeta {
    pub qualified_name: String,
    pub name: String,
    pub file_path: String,
    pub kind: String,
}

/// Deterministic lookup table mapping CSR node IDs to symbol metadata.
#[derive(Debug, Clone, Default)]
pub struct CsrSymbolTable {
    by_node: BTreeMap<u32, SymbolMeta>,
}

impl CsrSymbolTable {
    /// Builds a symbol table directly from precomputed `(node_id -> SymbolMeta)` entries.
    pub fn from_entries(by_node: BTreeMap<u32, SymbolMeta>) -> Self {
        Self { by_node }
    }

    /// Reconstructs CSR node-to-symbol mappings deterministically from a DevMap
    /// [`devmap_store::Store`] and its [`devmap_store::CsrGraphReader`].
    pub fn from_store_and_csr(
        store: &devmap_store::Store,
        csr: &devmap_store::CsrGraphReader,
    ) -> Self {
        let Ok(symbols) = store.all_symbols() else {
            return Self::default();
        };
        let mut by_name_hash: BTreeMap<u64, Vec<u32>> = BTreeMap::new();
        let mut file_hash_by_node: BTreeMap<u32, u64> = BTreeMap::new();
        for idx in 0..csr.node_count() {
            let nid = idx as u32;
            if let Some(rec) = csr.node(nid) {
                if rec.name_hash != 0 {
                    by_name_hash
                        .entry(rec.name_hash)
                        .or_default()
                        .push(rec.node_id);
                }
                if rec.file_path_hash != 0 {
                    file_hash_by_node.insert(rec.node_id, rec.file_path_hash);
                }
            }
        }
        let mut by_node = BTreeMap::new();
        for sym in symbols {
            if sym.kind.eq_ignore_ascii_case("file") {
                continue;
            }
            let f_hash = IncrementalDigestEngine::hash_bytes(sym.path.as_bytes());
            let candidates = [sym.qualified_name.as_str(), sym.name.as_str()];
            for cand in candidates {
                let h = IncrementalDigestEngine::hash_bytes(cand.as_bytes());
                if let Some(nids) = by_name_hash.get(&h) {
                    for &nid in nids {
                        let node_f = file_hash_by_node.get(&nid).copied().unwrap_or(0);
                        if node_f == 0 || node_f == f_hash {
                            by_node.entry(nid).or_insert_with(|| SymbolMeta {
                                qualified_name: sym.qualified_name.clone(),
                                name: sym.name.clone(),
                                file_path: sym.path.clone(),
                                kind: sym.kind.clone(),
                            });
                        }
                    }
                }
            }
        }
        Self { by_node }
    }

    pub fn get(&self, node_id: u32) -> Option<&SymbolMeta> {
        self.by_node.get(&node_id)
    }

    pub fn display_name(&self, node_id: u32) -> String {
        self.by_node
            .get(&node_id)
            .map(|m| {
                if !m.qualified_name.is_empty() {
                    m.qualified_name.clone()
                } else {
                    m.name.clone()
                }
            })
            .unwrap_or_else(|| format!("csr_node:{node_id}"))
    }
}

/// One directed edge along a semantic collision path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollisionEdgeHop {
    pub from_node: u32,
    pub to_node: u32,
    pub from_symbol: String,
    pub to_symbol: String,
    pub edge_attr: u16,
}

/// A shortest directed path linking a dirty symbol in one lane to a dirty symbol in another.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollisionPath {
    /// `"a_to_b"` or `"b_to_a"`.
    pub direction: String,
    pub hop_count: usize,
    pub hops: Vec<CollisionEdgeHop>,
}

/// Severity/risk tier of a detected multi-hop semantic collision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BreakingRisk {
    DirectSameSymbol,
    CallerCallee1Hop,
    TransitiveMultiHop,
    AstConfirmedBreaking,
}

/// Enriched cross-worktree semantic collision produced by Study 009.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MultiHopSemanticConflict {
    pub worktree_a: String,
    pub branch_a: Option<String>,
    pub worktree_b: String,
    pub branch_b: Option<String>,
    /// `"same_csr_node"`, `"caller_callee_1hop"`, or `"transitive_khop"`.
    pub relation: String,
    pub breaking_risk: BreakingRisk,
    pub min_hop_distance: usize,
    pub direct_dirty_node_overlap: usize,
    pub caller_callee_1hop_count: usize,
    pub transitive_khop_count: usize,
    pub colliding_symbols: Vec<String>,
    pub edge_paths: Vec<CollisionPath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ast_verification: Option<DevmapAstVerification>,
}

struct WorktreeReachability {
    reach_bits: RoaringBitmap,
    /// `node -> (parent_node, edge_attr, hop_depth)` for shortest-path reconstruction.
    parent: BTreeMap<u32, (u32, u16, usize)>,
}

fn compute_worktree_reachability(
    seeds: &RoaringBitmap,
    csr: &devmap_store::CsrGraphReader,
    max_hops: usize,
    max_visited: usize,
) -> WorktreeReachability {
    let mut reach_bits = RoaringBitmap::new();
    let mut parent: BTreeMap<u32, (u32, u16, usize)> = BTreeMap::new();
    if seeds.is_empty() || max_hops == 0 {
        return WorktreeReachability { reach_bits, parent };
    }

    let mut visited: BTreeSet<u32> = BTreeSet::new();
    let mut queue: VecDeque<(u32, usize)> = VecDeque::new();
    for s in seeds.to_vec() {
        if visited.insert(s) {
            queue.push_back((s, 0));
        }
    }

    while let Some((u, depth)) = queue.pop_front() {
        if depth >= max_hops {
            continue;
        }
        let targets = csr.outgoing_edges(u);
        let attrs = csr.edge_attributes(u);
        for (idx, &v) in targets.iter().enumerate() {
            if v == u {
                continue;
            }
            let attr = attrs.get(idx).copied().unwrap_or(0);
            let next_depth = depth + 1;
            if visited.insert(v) {
                reach_bits.insert(v);
                parent.insert(v, (u, attr, next_depth));
                if visited.len() < max_visited && next_depth < max_hops {
                    queue.push_back((v, next_depth));
                }
            }
        }
    }

    WorktreeReachability { reach_bits, parent }
}

fn reconstruct_path(
    target: u32,
    seeds: &RoaringBitmap,
    parent: &BTreeMap<u32, (u32, u16, usize)>,
    symbol_table: &CsrSymbolTable,
    direction: &str,
    max_hops: usize,
) -> Option<CollisionPath> {
    let mut rev_hops = Vec::new();
    let mut cur = target;
    let mut guard = 0usize;
    while !seeds.contains(cur) && guard <= max_hops {
        let &(prev, attr, _) = parent.get(&cur)?;
        rev_hops.push(CollisionEdgeHop {
            from_node: prev,
            to_node: cur,
            from_symbol: symbol_table.display_name(prev),
            to_symbol: symbol_table.display_name(cur),
            edge_attr: attr,
        });
        cur = prev;
        guard += 1;
    }
    if rev_hops.is_empty() {
        return None;
    }
    rev_hops.reverse();
    let hop_count = rev_hops.len();
    Some(CollisionPath {
        direction: direction.to_string(),
        hop_count,
        hops: rev_hops,
    })
}

#[allow(clippy::too_many_arguments)]
fn evaluate_pair(
    wt_a: &str,
    br_a: Option<&String>,
    bits_a: &RoaringBitmap,
    reach_a: &WorktreeReachability,
    wt_b: &str,
    br_b: Option<&String>,
    bits_b: &RoaringBitmap,
    reach_b: &WorktreeReachability,
    symbol_table: &CsrSymbolTable,
    config: &MultiHopConfig,
    repo_opt: Option<&Path>,
) -> Option<MultiHopSemanticConflict> {
    let max_hops = config.max_hops.clamp(1, 6);
    let direct_hits: Vec<u32> = bits_a
        .to_vec()
        .into_iter()
        .filter(|u| bits_b.contains(*u))
        .collect();
    let a_to_b_hits: Vec<u32> = reach_a
        .reach_bits
        .to_vec()
        .into_iter()
        .filter(|v| bits_b.contains(*v))
        .collect();
    let b_to_a_hits: Vec<u32> = reach_b
        .reach_bits
        .to_vec()
        .into_iter()
        .filter(|v| bits_a.contains(*v))
        .collect();

    if direct_hits.is_empty() && a_to_b_hits.is_empty() && b_to_a_hits.is_empty() {
        return None;
    }

    let mut colliding_symbols: BTreeSet<String> = BTreeSet::new();
    for &nid in &direct_hits {
        colliding_symbols.insert(symbol_table.display_name(nid));
    }

    let mut linked_1hop = 0usize;
    let mut transitive_khop = 0usize;
    let mut min_hop = if !direct_hits.is_empty() {
        0usize
    } else {
        usize::MAX
    };
    let mut edge_paths: Vec<CollisionPath> = Vec::new();

    for &target in &a_to_b_hits {
        if let Some(&(_, _, depth)) = reach_a.parent.get(&target) {
            min_hop = min_hop.min(depth);
            if depth == 1 {
                linked_1hop += 1;
            } else {
                transitive_khop += 1;
            }
            colliding_symbols.insert(symbol_table.display_name(target));
            if edge_paths.len() < config.max_paths_per_pair {
                if let Some(path) = reconstruct_path(
                    target,
                    bits_a,
                    &reach_a.parent,
                    symbol_table,
                    "a_to_b",
                    max_hops,
                ) {
                    if let Some(first) = path.hops.first() {
                        colliding_symbols.insert(first.from_symbol.clone());
                    }
                    edge_paths.push(path);
                }
            }
        }
    }

    for &target in &b_to_a_hits {
        if let Some(&(_, _, depth)) = reach_b.parent.get(&target) {
            min_hop = min_hop.min(depth);
            if depth == 1 {
                linked_1hop += 1;
            } else {
                transitive_khop += 1;
            }
            colliding_symbols.insert(symbol_table.display_name(target));
            if edge_paths.len() < config.max_paths_per_pair {
                if let Some(path) = reconstruct_path(
                    target,
                    bits_b,
                    &reach_b.parent,
                    symbol_table,
                    "b_to_a",
                    max_hops,
                ) {
                    if let Some(first) = path.hops.first() {
                        colliding_symbols.insert(first.from_symbol.clone());
                    }
                    edge_paths.push(path);
                }
            }
        }
    }

    let (relation, mut breaking_risk) = if !direct_hits.is_empty() {
        ("same_csr_node", BreakingRisk::DirectSameSymbol)
    } else if linked_1hop > 0 {
        ("caller_callee_1hop", BreakingRisk::CallerCallee1Hop)
    } else {
        ("transitive_khop", BreakingRisk::TransitiveMultiHop)
    };

    let ast_verification = if config.enable_devmap_mcp {
        if let Some(repo) = repo_opt {
            let mut targets = Vec::new();
            if let Some(b) = br_a {
                targets.push(b.clone());
            }
            if let Some(b) = br_b {
                targets.push(b.clone());
            }
            if targets.len() == 2 {
                let res = call_devmap_semantic_conflicts(
                    repo,
                    &targets,
                    None,
                    Duration::from_millis(config.devmap_mcp_timeout_ms),
                )
                .ok();
                if let Some(ref v) = res {
                    if v.breaking_detected {
                        breaking_risk = BreakingRisk::AstConfirmedBreaking;
                    }
                }
                res
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };

    Some(MultiHopSemanticConflict {
        worktree_a: wt_a.to_string(),
        branch_a: br_a.cloned(),
        worktree_b: wt_b.to_string(),
        branch_b: br_b.cloned(),
        relation: relation.to_string(),
        breaking_risk,
        min_hop_distance: if min_hop == usize::MAX { 1 } else { min_hop },
        direct_dirty_node_overlap: direct_hits.len(),
        caller_callee_1hop_count: linked_1hop,
        transitive_khop_count: transitive_khop,
        colliding_symbols: colliding_symbols.into_iter().collect(),
        edge_paths,
        ast_verification,
    })
}

/// Computes bounded k-hop semantic collisions across all dirty worktree overlays
/// using precomputed per-worktree multi-source BFS so 100-branch scans stay fast.
pub fn compute_multihop_semantic_conflicts(
    overlays: &[(String, Option<String>, RoaringBitmap)],
    csr: &devmap_store::CsrGraphReader,
    symbol_table: &CsrSymbolTable,
    config: &MultiHopConfig,
    repo_opt: Option<&Path>,
) -> Result<Vec<MultiHopSemanticConflict>, SemanticCollisionError> {
    require_runtime_flag()?;
    let max_hops = config.max_hops.clamp(1, 6);
    let max_visited = config.max_visited_per_worktree.max(16);

    let reaches: Vec<WorktreeReachability> = overlays
        .iter()
        .map(|(_, _, bits)| compute_worktree_reachability(bits, csr, max_hops, max_visited))
        .collect();

    let mut conflicts = Vec::new();
    for i in 0..overlays.len() {
        let (wt_a, br_a, bits_a) = &overlays[i];
        if bits_a.is_empty() {
            continue;
        }
        for j in (i + 1)..overlays.len() {
            let (wt_b, br_b, bits_b) = &overlays[j];
            if bits_b.is_empty() {
                continue;
            }
            if let Some(hit) = evaluate_pair(
                wt_a,
                br_a.as_ref(),
                bits_a,
                &reaches[i],
                wt_b,
                br_b.as_ref(),
                bits_b,
                &reaches[j],
                symbol_table,
                config,
                repo_opt,
            ) {
                conflicts.push(hit);
            }
        }
    }
    Ok(conflicts)
}

/// Evaluates a planned candidate change against active sibling worktree overlays
/// using bounded k-hop CSR blast-radius intersection and symbol attribution.
#[allow(clippy::too_many_arguments)]
pub fn preflight_multihop_lane_change(
    checkout_ref: &str,
    cand_branch: Option<&str>,
    cand_bits: &RoaringBitmap,
    overlays: &[(String, Option<String>, RoaringBitmap)],
    csr: &devmap_store::CsrGraphReader,
    symbol_table: &CsrSymbolTable,
    config: &MultiHopConfig,
    repo_opt: Option<&Path>,
) -> Result<Vec<MultiHopSemanticConflict>, SemanticCollisionError> {
    require_runtime_flag()?;
    if cand_bits.is_empty() {
        return Ok(Vec::new());
    }
    let max_hops = config.max_hops.clamp(1, 6);
    let max_visited = config.max_visited_per_worktree.max(16);
    let cand_reach = compute_worktree_reachability(cand_bits, csr, max_hops, max_visited);
    let cand_br = cand_branch.map(str::to_string);

    let mut hits = Vec::new();
    for (wt, br, bits) in overlays {
        if bits.is_empty() {
            continue;
        }
        let wt_reach = compute_worktree_reachability(bits, csr, max_hops, max_visited);
        if let Some(hit) = evaluate_pair(
            checkout_ref,
            cand_br.as_ref(),
            cand_bits,
            &cand_reach,
            wt,
            br.as_ref(),
            bits,
            &wt_reach,
            symbol_table,
            config,
            repo_opt,
        ) {
            hits.push(hit);
        }
    }
    Ok(hits)
}
