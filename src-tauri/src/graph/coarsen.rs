//! Feature-gated topological supernode coarsening for large Git commit DAGs.
//!
//! Collapses two classes of redundant topology while preserving column-0
//! mainline alignment, all ref decorations, and 100% ancestor reachability:
//!
//! 1. **Context-Preserving Squash Merge (CSM) bubbles** (Kim et al., Githru,
//!    IEEE TVCG 27(2):656-666, 2021, DOI 10.1109/TVCG.2020.3030414): commits
//!    exclusively reachable from a merge commit's non-first parent(s) (not on
//!    the mainline, not ref-decorated, not shared with any commit outside the
//!    bubble) collapse into a CSM supernode attached to the merge commit.
//!    External parents of the bubble that are already reachable along the merge
//!    commit's first-parent chain are elided as transitive edges, eliminating
//!    redundant side-branch lane allocations while preserving exact ancestry.
//! 2. **Maximal undecorated linear chains** (length >= 2): contiguous runs of
//!    undecorated, non-merge, non-CSM commits with single in-window parent and
//!    single in-window child collapse into a single supernode row retaining
//!    head commit, tail commit, commit count, and time span.
//!
//! Both transformations enforce GrouseFlocks edge and connectivity conservation
//! invariants (Archambault, Munzner, and Auber, IEEE TVCG 14(4):900-913, 2008,
//! DOI 10.1109/TVCG.2008.34): every ancestor path in the coarsened DAG
//! corresponds to a valid path in the raw DAG, and every raw ancestor
//! relationship between distinct representatives is preserved.

use super::{mainline_chain_ids, MainlineHint, RawCommitNode, RefDecoration};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};

/// Runtime environment variable that activates coarsening when the crate is
/// compiled with `--features research-graph-coarsening`.
pub const RUNTIME_ENV_VAR: &str = "WAYLODE_RESEARCH_GRAPH_COARSENING";

/// Returns `true` when `WAYLODE_RESEARCH_GRAPH_COARSENING=1` is set in the
/// process environment.
pub fn is_runtime_enabled() -> bool {
    std::env::var(RUNTIME_ENV_VAR)
        .map(|v| v.trim() == "1")
        .unwrap_or(false)
}

/// Kind of collapsed topological supernode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupernodeKind {
    /// A maximal undecorated linear commit chain of length >= 2.
    LinearChain,
    /// A Context-Preserving Squash Merge (CSM) bubble attached to a merge commit.
    SquashMergeBubble,
}

/// Metadata describing one collapsed supernode row in the coarsened DAG.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupernodeMeta {
    /// Deterministic supernode identifier (equals `head_id`).
    pub id: String,
    pub kind: SupernodeKind,
    /// Newest commit in the supernode (the merge commit for CSM bubbles, or
    /// the top commit of a linear chain).
    pub head_id: String,
    /// Oldest commit in the supernode.
    pub tail_id: String,
    /// All raw commit IDs represented by this supernode, in topological order
    /// (newest first). For a CSM bubble this includes the merge commit followed
    /// by the absorbed side-branch commits.
    pub commit_ids: Vec<String>,
    /// Number of commits collapsed into this supernode. For a linear chain this
    /// is the chain length (>= 2); for a CSM bubble this is the number of
    /// absorbed side-branch commits (>= 1).
    pub commit_count: usize,
    pub oldest_timestamp: i64,
    pub newest_timestamp: i64,
    /// Present for `SquashMergeBubble`: the merge commit that owns the bubble.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_commit_id: Option<String>,
    /// Optional branch badge extracted from the merge commit summary (e.g.
    /// `Merge pull request #42 from owner/feat` -> `owner/feat`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_label: Option<String>,
}

/// Controls which coarsening passes run and which supernodes are currently
/// expanded by interactive drill-down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoarsenOptions {
    /// Supernode IDs currently expanded in place by the user.
    pub expanded_supernodes: HashSet<String>,
    /// Enable Pass 1: Context-Preserving Squash Merge bubbles.
    pub collapse_merge_bubbles: bool,
    /// Enable Pass 2: maximal undecorated linear chains (length >= 2).
    pub collapse_linear_chains: bool,
}

impl Default for CoarsenOptions {
    fn default() -> Self {
        Self {
            expanded_supernodes: HashSet::new(),
            collapse_merge_bubbles: true,
            collapse_linear_chains: true,
        }
    }
}

/// Output of [`coarsen_graph`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoarsenedGraph {
    /// Topologically sorted coarsened commit DAG ready for [`super::LaneSolver`].
    pub commits: Vec<RawCommitNode>,
    /// Metadata for every collapsed supernode present in `commits`, in
    /// topological order.
    pub supernodes: Vec<SupernodeMeta>,
    /// Maps every raw commit ID in the input window to its representative node
    /// ID in `commits` (itself if uncollapsed, or its owning supernode ID).
    pub commit_to_supernode: HashMap<String, String>,
    /// Number of raw commits before coarsening.
    pub raw_commit_count: usize,
}

/// Runs deterministic topological supernode coarsening on a newest-first
/// topologically sorted commit window.
///
/// Never hides any ref-decorated commit, preserves column-0 mainline ordering,
/// and guarantees GrouseFlocks edge and reachability conservation.
pub fn coarsen_graph(
    commits: &[RawCommitNode],
    refs: &[RefDecoration],
    hint: &MainlineHint,
    options: &CoarsenOptions,
) -> CoarsenedGraph {
    let n = commits.len();
    if n == 0 {
        return CoarsenedGraph {
            commits: Vec::new(),
            supernodes: Vec::new(),
            commit_to_supernode: HashMap::new(),
            raw_commit_count: 0,
        };
    }

    // Build first-occurrence row index matching LaneSolver's contract.
    let mut row_of: HashMap<&str, usize> = HashMap::with_capacity(n);
    for (idx, commit) in commits.iter().enumerate() {
        if !commit.id.is_empty() {
            row_of.entry(commit.id.as_str()).or_insert(idx);
        }
    }

    // Protected commits: every ref-decorated commit plus mainline hint tips.
    // These must never be hidden inside a collapsed supernode.
    let mut protected: HashSet<&str> = HashSet::with_capacity(refs.len() + 4);
    for r in refs {
        if !r.commit_id.is_empty() {
            protected.insert(r.commit_id.as_str());
        }
    }
    for tip in &hint.branch_tips {
        if !tip.is_empty() {
            protected.insert(tip.as_str());
        }
    }
    if let Some(ref fb) = hint.fallback_tip {
        if !fb.is_empty() {
            protected.insert(fb.as_str());
        }
    }

    // Pinned mainline chain (column 0), tip-first.
    let mainline_ids = mainline_chain_ids(commits, hint);
    let mut mainline_pos: HashMap<&str, usize> = HashMap::with_capacity(mainline_ids.len());
    for (pos, id) in mainline_ids.iter().enumerate() {
        mainline_pos.insert(id.as_str(), pos);
    }

    // Compute in-window in-degree (count of distinct child rows pointing to each row).
    let mut in_degree: Vec<usize> = vec![0; n];
    for (i, commit) in commits.iter().enumerate() {
        let mut seen_parents: Vec<usize> = Vec::new();
        for pid in &commit.parent_ids {
            if let Some(&prow) = row_of.get(pid.as_str()) {
                if prow > i && !seen_parents.contains(&prow) {
                    seen_parents.push(prow);
                    in_degree[prow] += 1;
                }
            }
        }
    }

    // Mapping from raw commit index -> representative commit ID (initially itself).
    let mut commit_to_supernode: HashMap<String, String> = HashMap::with_capacity(n);
    for commit in commits {
        commit_to_supernode.insert(commit.id.clone(), commit.id.clone());
    }

    // ---- Pass 1: Context-Preserving Squash Merge (CSM) bubbles -------------
    let mut absorbed: Vec<bool> = vec![false; n];
    let mut csm_meta_by_row: HashMap<usize, SupernodeMeta> = HashMap::new();
    let mut rewritten_parents: HashMap<usize, Vec<String>> = HashMap::new();

    if options.collapse_merge_bubbles {
        let mut matched_children: HashMap<usize, usize> = HashMap::new();
        let mut queue: VecDeque<usize> = VecDeque::new();

        for i in 0..n {
            if absorbed[i] {
                continue;
            }
            let merge = &commits[i];
            if merge.parent_ids.len() < 2 {
                continue;
            }
            if options.expanded_supernodes.contains(&merge.id) {
                continue;
            }

            let first_parent_id = merge.parent_ids[0].as_str();
            let first_parent_row = row_of.get(first_parent_id).copied().filter(|&r| r > i);

            matched_children.clear();
            queue.clear();

            // Seed from non-first in-window parents distinct from first_parent.
            let mut seeded_non_first: Vec<usize> = Vec::new();
            for pid in merge.parent_ids.iter().skip(1) {
                if let Some(&prow) = row_of.get(pid.as_str()) {
                    if prow > i
                        && Some(prow) != first_parent_row
                        && !seeded_non_first.contains(&prow)
                    {
                        seeded_non_first.push(prow);
                        let count = matched_children.entry(prow).or_insert(0);
                        *count += 1;
                        if *count == in_degree[prow]
                            && is_csm_bubble_eligible(
                                prow,
                                commits,
                                &absorbed,
                                &protected,
                                &mainline_pos,
                            )
                        {
                            queue.push_back(prow);
                        }
                    }
                }
            }

            let mut bubble: Vec<usize> = Vec::new();
            let mut in_bubble: HashSet<usize> = HashSet::new();

            while let Some(u) = queue.pop_front() {
                if !in_bubble.insert(u) {
                    continue;
                }
                bubble.push(u);

                let mut seen_u_parents: Vec<usize> = Vec::new();
                for pid in &commits[u].parent_ids {
                    if let Some(&prow) = row_of.get(pid.as_str()) {
                        if prow > u && !seen_u_parents.contains(&prow) {
                            seen_u_parents.push(prow);
                            let count = matched_children.entry(prow).or_insert(0);
                            *count += 1;
                            if *count == in_degree[prow]
                                && !in_bubble.contains(&prow)
                                && is_csm_bubble_eligible(
                                    prow,
                                    commits,
                                    &absorbed,
                                    &protected,
                                    &mainline_pos,
                                )
                            {
                                queue.push_back(prow);
                            }
                        }
                    }
                }
            }

            if bubble.is_empty() {
                continue;
            }

            // Sort bubble rows in topological order (ascending row index).
            bubble.sort_unstable();

            let mut oldest_ts = merge.timestamp;
            let mut newest_ts = merge.timestamp;
            let mut commit_ids: Vec<String> = Vec::with_capacity(bubble.len() + 1);
            commit_ids.push(merge.id.clone());

            for &u in &bubble {
                absorbed[u] = true;
                commit_to_supernode.insert(commits[u].id.clone(), merge.id.clone());
                let ts = commits[u].timestamp;
                oldest_ts = oldest_ts.min(ts);
                newest_ts = newest_ts.max(ts);
                commit_ids.push(commits[u].id.clone());
            }

            let tail_row = *bubble.last().expect("non-empty bubble");
            let tail_id = commits[tail_row].id.clone();

            // Rewrite merge commit's parents:
            // 1. Always preserve first parent first (mainline / first-parent order).
            // 2. Keep any non-first parent of `merge` that was NOT absorbed.
            // 3. Keep any external parent of the bubble that is NOT already
            //    reachable from `merge` via its first-parent chain.
            let mut new_parents: Vec<String> = Vec::new();
            push_unique(&mut new_parents, first_parent_id);

            for pid in merge.parent_ids.iter().skip(1) {
                if let Some(&prow) = row_of.get(pid.as_str()) {
                    if in_bubble.contains(&prow) {
                        continue;
                    }
                }
                push_unique(&mut new_parents, pid);
            }

            for &u in &bubble {
                for pid in &commits[u].parent_ids {
                    if let Some(&prow) = row_of.get(pid.as_str()) {
                        if in_bubble.contains(&prow) {
                            continue;
                        }
                        if is_reachable_from_first_parent(
                            i,
                            first_parent_row,
                            prow,
                            commits,
                            &row_of,
                            &mainline_pos,
                            &in_bubble,
                        ) {
                            continue;
                        }
                    }
                    push_unique(&mut new_parents, pid);
                }
            }

            rewritten_parents.insert(i, new_parents);
            csm_meta_by_row.insert(
                i,
                SupernodeMeta {
                    id: merge.id.clone(),
                    kind: SupernodeKind::SquashMergeBubble,
                    head_id: merge.id.clone(),
                    tail_id,
                    commit_ids,
                    commit_count: bubble.len(),
                    oldest_timestamp: oldest_ts,
                    newest_timestamp: newest_ts,
                    merge_commit_id: Some(merge.id.clone()),
                    branch_label: extract_branch_label(&merge.summary),
                },
            );
        }
    }

    // Assemble post-CSM surviving commits in original topological order.
    let mut post_csm: Vec<RawCommitNode> = Vec::with_capacity(n);
    let mut post_is_csm: Vec<bool> = Vec::with_capacity(n);
    let mut post_csm_meta: Vec<Option<SupernodeMeta>> = Vec::with_capacity(n);

    for (i, commit) in commits.iter().enumerate() {
        if absorbed[i] {
            continue;
        }
        let mut node = commit.clone();
        if let Some(parents) = rewritten_parents.remove(&i) {
            node.parent_ids = parents;
        }
        let meta = csm_meta_by_row.remove(&i);
        post_is_csm.push(meta.is_some());
        post_csm_meta.push(meta);
        post_csm.push(node);
    }

    // ---- Pass 2: Maximal undecorated linear chains (length >= 2) -----------
    let m = post_csm.len();
    let mut final_commits: Vec<RawCommitNode> = Vec::with_capacity(m);
    let mut supernodes: Vec<SupernodeMeta> = Vec::new();

    if !options.collapse_linear_chains {
        for (idx, node) in post_csm.into_iter().enumerate() {
            if let Some(meta) = post_csm_meta[idx].take() {
                supernodes.push(meta);
            }
            final_commits.push(node);
        }
        return CoarsenedGraph {
            commits: final_commits,
            supernodes,
            commit_to_supernode,
            raw_commit_count: n,
        };
    }

    let mut post_row_of: HashMap<&str, usize> = HashMap::with_capacity(m);
    for (idx, commit) in post_csm.iter().enumerate() {
        if !commit.id.is_empty() {
            post_row_of.entry(commit.id.as_str()).or_insert(idx);
        }
    }

    let mut post_in_degree: Vec<usize> = vec![0; m];
    for (i, commit) in post_csm.iter().enumerate() {
        let mut seen: Vec<usize> = Vec::new();
        for pid in &commit.parent_ids {
            if let Some(&prow) = post_row_of.get(pid.as_str()) {
                if prow > i && !seen.contains(&prow) {
                    seen.push(prow);
                    post_in_degree[prow] += 1;
                }
            }
        }
    }

    let is_linear_eligible = |idx: usize| -> bool {
        !post_is_csm[idx]
            && post_csm[idx].parent_ids.len() <= 1
            && !protected.contains(post_csm[idx].id.as_str())
    };

    let mut consumed: Vec<bool> = vec![false; m];

    for i in 0..m {
        if consumed[i] {
            continue;
        }

        if let Some(meta) = post_csm_meta[i].take() {
            supernodes.push(meta);
            final_commits.push(post_csm[i].clone());
            continue;
        }

        if is_linear_eligible(i) {
            let mut chain: Vec<usize> = vec![i];
            let mut curr = i;
            while post_csm[curr].parent_ids.len() == 1 {
                let pid = post_csm[curr].parent_ids[0].as_str();
                let Some(&prow) = post_row_of.get(pid) else {
                    break;
                };
                if prow <= curr
                    || consumed[prow]
                    || post_in_degree[prow] != 1
                    || !is_linear_eligible(prow)
                {
                    break;
                }
                chain.push(prow);
                curr = prow;
            }

            if chain.len() >= 2 && !options.expanded_supernodes.contains(&post_csm[i].id) {
                let head = &post_csm[chain[0]];
                let tail = &post_csm[*chain.last().expect("chain len >= 2")];

                let mut oldest_ts = head.timestamp;
                let mut newest_ts = head.timestamp;
                let mut commit_ids: Vec<String> = Vec::with_capacity(chain.len());

                for &idx in &chain {
                    consumed[idx] = true;
                    let c = &post_csm[idx];
                    oldest_ts = oldest_ts.min(c.timestamp);
                    newest_ts = newest_ts.max(c.timestamp);
                    commit_ids.push(c.id.clone());
                    commit_to_supernode.insert(c.id.clone(), head.id.clone());
                }

                let collapsed_node = RawCommitNode {
                    id: head.id.clone(),
                    parent_ids: tail.parent_ids.clone(),
                    timestamp: head.timestamp,
                    author_name: head.author_name.clone(),
                    author_email: head.author_email.clone(),
                    summary: head.summary.clone(),
                };
                final_commits.push(collapsed_node);
                supernodes.push(SupernodeMeta {
                    id: head.id.clone(),
                    kind: SupernodeKind::LinearChain,
                    head_id: head.id.clone(),
                    tail_id: tail.id.clone(),
                    commit_ids,
                    commit_count: chain.len(),
                    oldest_timestamp: oldest_ts,
                    newest_timestamp: newest_ts,
                    merge_commit_id: None,
                    branch_label: None,
                });
                continue;
            }
        }

        consumed[i] = true;
        final_commits.push(post_csm[i].clone());
    }

    CoarsenedGraph {
        commits: final_commits,
        supernodes,
        commit_to_supernode,
        raw_commit_count: n,
    }
}

fn is_csm_bubble_eligible(
    row: usize,
    commits: &[RawCommitNode],
    absorbed: &[bool],
    protected: &HashSet<&str>,
    mainline_pos: &HashMap<&str, usize>,
) -> bool {
    if absorbed[row] {
        return false;
    }
    let id = commits[row].id.as_str();
    !protected.contains(id) && !mainline_pos.contains_key(id)
}

/// Returns `true` when `target_row` is guaranteed to be reachable from
/// `merge_row`'s first parent without traversing `in_bubble`.
///
/// Eliding such transitive fork-base edges removes redundant side-branch lane
/// allocations while preserving 100% GrouseFlocks reachability conservation.
fn is_reachable_from_first_parent(
    merge_row: usize,
    first_parent_row: Option<usize>,
    target_row: usize,
    commits: &[RawCommitNode],
    row_of: &HashMap<&str, usize>,
    mainline_pos: &HashMap<&str, usize>,
    in_bubble: &HashSet<usize>,
) -> bool {
    let Some(p0_row) = first_parent_row else {
        return false;
    };
    if target_row <= merge_row || target_row < p0_row {
        return false;
    }
    if p0_row == target_row {
        return true;
    }
    // O(1) fast path: both commits lie on the pinned mainline chain.
    if let (Some(&m_pos), Some(&t_pos)) = (
        mainline_pos.get(commits[merge_row].id.as_str()),
        mainline_pos.get(commits[target_row].id.as_str()),
    ) {
        return t_pos > m_pos;
    }
    // Fast first-parent walk before general bounded DAG search.
    let mut curr = p0_row;
    while let Some(first_parent) = commits[curr].parent_ids.first() {
        let Some(&prow) = row_of.get(first_parent.as_str()) else {
            break;
        };
        if prow <= curr || prow > target_row {
            break;
        }
        if prow == target_row {
            return true;
        }
        curr = prow;
    }
    // Bounded DAG search from p0_row restricted to rows <= target_row and
    // outside `in_bubble`. Cap visited nodes to keep worst-case O(1) per merge.
    const MAX_VISIT: usize = 512;
    let mut stack: Vec<usize> = vec![p0_row];
    let mut visited: HashSet<usize> = HashSet::new();
    visited.insert(p0_row);
    while let Some(u) = stack.pop() {
        if visited.len() > MAX_VISIT {
            return false;
        }
        for pid in &commits[u].parent_ids {
            let Some(&prow) = row_of.get(pid.as_str()) else {
                continue;
            };
            if prow <= u || prow > target_row || in_bubble.contains(&prow) {
                continue;
            }
            if prow == target_row {
                return true;
            }
            if visited.insert(prow) {
                stack.push(prow);
            }
        }
    }
    false
}

fn push_unique(parents: &mut Vec<String>, id: &str) {
    if !parents.iter().any(|p| p == id) {
        parents.push(id.to_string());
    }
}

/// Extracts a concise branch or PR badge from common Git merge commit summaries.
fn extract_branch_label(summary: &str) -> Option<String> {
    let trimmed = summary.trim();
    if let Some(rest) = trimmed.strip_prefix("Merge pull request ") {
        if let Some((pr, branch)) = rest.split_once(" from ") {
            let pr = pr.trim();
            let branch = branch.trim();
            if !branch.is_empty() {
                return Some(format!("{pr} ({branch})"));
            }
            if !pr.is_empty() {
                return Some(pr.to_string());
            }
        }
    }
    if let Some(rest) = trimmed.strip_prefix("Merge branch '") {
        if let Some((branch, _)) = rest.split_once('\'') {
            if !branch.is_empty() {
                return Some(branch.to_string());
            }
        }
    }
    if let Some(rest) = trimmed.strip_prefix("Merge remote-tracking branch '") {
        if let Some((branch, _)) = rest.split_once('\'') {
            if !branch.is_empty() {
                return Some(branch.to_string());
            }
        }
    }
    None
}

/// Verifies GrouseFlocks edge and connectivity conservation invariants between
/// `raw` and `coarsened`:
///
/// 1. Every in-window coarsened edge `(U -> V)` satisfies `row(V) > row(U)`
///    (strict topological order) and corresponds to a valid non-empty directed
///    path in `raw` from some commit in `U` to some commit in `V` (soundness).
/// 2. Every raw in-window edge `(a -> b)` with `rep(a) != rep(b)` has `rep(b)`
///    reachable from `rep(a)` in `coarsened` (completeness / ancestry conservation).
/// 3. Every ref-decorated commit appears directly as its own row in `coarsened`
///    and is never hidden inside another supernode.
pub fn verify_ancestry_conservation(
    raw: &[RawCommitNode],
    coarsened: &CoarsenedGraph,
    refs: &[RefDecoration],
) -> Result<(), String> {
    let raw_n = raw.len();
    let coarse_n = coarsened.commits.len();

    let mut raw_row: HashMap<&str, usize> = HashMap::with_capacity(raw_n);
    for (i, c) in raw.iter().enumerate() {
        raw_row.entry(c.id.as_str()).or_insert(i);
    }

    let mut coarse_row: HashMap<&str, usize> = HashMap::with_capacity(coarse_n);
    for (i, c) in coarsened.commits.iter().enumerate() {
        coarse_row.entry(c.id.as_str()).or_insert(i);
    }

    // 0. Every raw commit must map to an existing coarsened node.
    for c in raw {
        let Some(rep) = coarsened.commit_to_supernode.get(&c.id) else {
            return Err(format!(
                "raw commit {} missing from commit_to_supernode",
                c.id
            ));
        };
        if !coarse_row.contains_key(rep.as_str()) {
            return Err(format!(
                "representative {rep} for raw commit {} not found in coarsened commits",
                c.id
            ));
        }
    }

    // 1. Ref-decorated commits present in raw must never be hidden.
    for r in refs {
        if raw_row.contains_key(r.commit_id.as_str()) {
            if !coarse_row.contains_key(r.commit_id.as_str()) {
                return Err(format!(
                    "ref-decorated commit {} ({}) was hidden by coarsening",
                    r.commit_id, r.name
                ));
            }
            if coarsened
                .commit_to_supernode
                .get(&r.commit_id)
                .map(String::as_str)
                != Some(r.commit_id.as_str())
            {
                return Err(format!(
                    "ref-decorated commit {} ({}) mapped to different supernode",
                    r.commit_id, r.name
                ));
            }
        }
    }

    // 2. Topological order in coarsened graph.
    for (i, c) in coarsened.commits.iter().enumerate() {
        for pid in &c.parent_ids {
            if let Some(&prow) = coarse_row.get(pid.as_str()) {
                if prow <= i {
                    return Err(format!(
                        "coarsened topological violation: {} (row {i}) -> {pid} (row {prow})",
                        c.id
                    ));
                }
            }
        }
    }

    // Build bitset reachability on coarsened DAG for exact O((V+E)*V/64) verification.
    let words = coarse_n.div_ceil(64);
    let mut coarse_reach: Vec<Vec<u64>> = vec![vec![0u64; words]; coarse_n];
    for i in (0..coarse_n).rev() {
        coarse_reach[i][i / 64] |= 1u64 << (i % 64);
        for pid in &coarsened.commits[i].parent_ids {
            if let Some(&prow) = coarse_row.get(pid.as_str()) {
                for w in 0..words {
                    let bits = coarse_reach[prow][w];
                    coarse_reach[i][w] |= bits;
                }
            }
        }
    }

    // 3. Completeness: every raw in-window edge (a -> b) with rep(a) != rep(b)
    //    must have rep(b) reachable from rep(a) in the coarsened DAG.
    for (i, c) in raw.iter().enumerate() {
        let rep_a = coarsened.commit_to_supernode[&c.id].as_str();
        let row_a = coarse_row[rep_a];
        for pid in &c.parent_ids {
            if let Some(&prow) = raw_row.get(pid.as_str()) {
                if prow <= i {
                    continue;
                }
                let rep_b = coarsened.commit_to_supernode[pid].as_str();
                if rep_a == rep_b {
                    continue;
                }
                let row_b = coarse_row[rep_b];
                if (coarse_reach[row_a][row_b / 64] & (1u64 << (row_b % 64))) == 0 {
                    return Err(format!(
                        "lost ancestry: raw edge {} -> {pid} (reps {rep_a} -> {rep_b}) not reachable in coarsened DAG",
                        c.id
                    ));
                }
            }
        }
    }

    // 4. Soundness: every coarsened edge (U -> V) must correspond to a valid
    //    directed path from U's head commit to V's head commit (or a member of V)
    //    in the raw DAG.
    let raw_words = raw_n.div_ceil(64);
    let mut raw_reach: Vec<Vec<u64>> = vec![vec![0u64; raw_words]; raw_n];
    for i in (0..raw_n).rev() {
        raw_reach[i][i / 64] |= 1u64 << (i % 64);
        for pid in &raw[i].parent_ids {
            if let Some(&prow) = raw_row.get(pid.as_str()) {
                if prow > i {
                    for w in 0..raw_words {
                        let bits = raw_reach[prow][w];
                        raw_reach[i][w] |= bits;
                    }
                }
            }
        }
    }

    for c in &coarsened.commits {
        let Some(&u_raw) = raw_row.get(c.id.as_str()) else {
            return Err(format!("coarsened node {} not in raw commits", c.id));
        };
        for pid in &c.parent_ids {
            if let Some(&v_raw) = raw_row.get(pid.as_str()) {
                if (raw_reach[u_raw][v_raw / 64] & (1u64 << (v_raw % 64))) == 0 {
                    return Err(format!(
                        "spurious coarsened edge: {} -> {pid} has no path in raw DAG",
                        c.id
                    ));
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::{LaneSolver, RefKind, MAINLINE_COLUMN};

    fn commit(id: &str, parents: &[&str], ts: i64, summary: &str) -> RawCommitNode {
        RawCommitNode {
            id: id.to_string(),
            parent_ids: parents.iter().map(|s| s.to_string()).collect(),
            timestamp: ts,
            author_name: "Dev".to_string(),
            author_email: "dev@example.com".to_string(),
            summary: summary.to_string(),
        }
    }

    fn local_ref(name: &str, commit_id: &str, is_head: bool) -> RefDecoration {
        RefDecoration {
            name: name.to_string(),
            kind: RefKind::Local,
            commit_id: commit_id.to_string(),
            is_head,
            remote: None,
        }
    }

    #[test]
    fn collapses_maximal_undecorated_linear_chains_and_preserves_refs() {
        // c0 (main, HEAD) -> c1 -> c2 -> c3 -> c4 (v1.0 tag) -> c5 -> c6
        let raw = vec![
            commit("c0", &["c1"], 700, "tip"),
            commit("c1", &["c2"], 600, "a"),
            commit("c2", &["c3"], 500, "b"),
            commit("c3", &["c4"], 400, "c"),
            commit("c4", &["c5"], 300, "tagged"),
            commit("c5", &["c6"], 200, "d"),
            commit("c6", &[], 100, "root"),
        ];
        let refs = vec![
            local_ref("main", "c0", true),
            RefDecoration {
                name: "v1.0".to_string(),
                kind: RefKind::Tag,
                commit_id: "c4".to_string(),
                is_head: false,
                remote: None,
            },
        ];
        let hint = MainlineHint {
            branch_tips: vec!["c0".to_string()],
            fallback_tip: Some("c0".to_string()),
        };

        let coarsened = coarsen_graph(&raw, &refs, &hint, &CoarsenOptions::default());
        assert_eq!(coarsened.commits.len(), 4); // c0, [c1..c3], c4, [c5..c6]
        assert_eq!(coarsened.supernodes.len(), 2);

        let s0 = &coarsened.supernodes[0];
        assert_eq!(s0.kind, SupernodeKind::LinearChain);
        assert_eq!(s0.head_id, "c1");
        assert_eq!(s0.tail_id, "c3");
        assert_eq!(s0.commit_count, 3);
        assert_eq!(s0.oldest_timestamp, 400);
        assert_eq!(s0.newest_timestamp, 600);

        let s1 = &coarsened.supernodes[1];
        assert_eq!(s1.kind, SupernodeKind::LinearChain);
        assert_eq!(s1.head_id, "c5");
        assert_eq!(s1.tail_id, "c6");
        assert_eq!(s1.commit_count, 2);

        verify_ancestry_conservation(&raw, &coarsened, &refs).expect("conservation");
    }

    #[test]
    fn collapses_csm_merge_bubble_and_elides_transitive_fork_edge() {
        // m0 (main) merges [m1, f2]; feature f2 -> f1 -> m2; mainline m1 -> m2
        let raw = vec![
            commit("m0", &["m1", "f2"], 500, "Merge branch 'feat/x' into main"),
            commit("f2", &["f1"], 450, "feat 2"),
            commit("f1", &["m2"], 400, "feat 1"),
            commit("m1", &["m2"], 350, "main 1"),
            commit("m2", &[], 300, "base"),
        ];
        let refs = vec![local_ref("main", "m0", true)];
        let hint = MainlineHint {
            branch_tips: vec!["m0".to_string()],
            fallback_tip: Some("m0".to_string()),
        };

        let coarsened = coarsen_graph(&raw, &refs, &hint, &CoarsenOptions::default());
        // f2 and f1 collapse into m0's CSM bubble; m1 and m2 collapse into a linear chain!
        assert_eq!(coarsened.commits.len(), 2); // m0 (CSM), [m1..m2] (LinearChain)
        assert_eq!(coarsened.commits[0].id, "m0");
        assert_eq!(coarsened.commits[0].parent_ids, vec!["m1".to_string()]);

        let csm = coarsened
            .supernodes
            .iter()
            .find(|s| s.kind == SupernodeKind::SquashMergeBubble)
            .expect("CSM supernode");
        assert_eq!(csm.merge_commit_id.as_deref(), Some("m0"));
        assert_eq!(csm.commit_count, 2);
        assert_eq!(csm.tail_id, "f1");
        assert_eq!(csm.branch_label.as_deref(), Some("feat/x"));

        // LaneSolver puts every surviving row on column 0 (peak lanes = 1).
        let rows = LaneSolver::new(12).solve_with_mainline(&coarsened.commits, &hint);
        assert!(rows.iter().all(|r| r.lane == MAINLINE_COLUMN));

        verify_ancestry_conservation(&raw, &coarsened, &refs).expect("conservation");
    }

    #[test]
    fn expand_and_collapse_round_trip_preserves_ancestry_and_mainline() {
        let raw = vec![
            commit(
                "m0",
                &["m1", "f2"],
                500,
                "Merge pull request #7 from org/feat",
            ),
            commit("f2", &["f1"], 450, "feat 2"),
            commit("f1", &["m2"], 400, "feat 1"),
            commit("m1", &["m2"], 350, "main 1"),
            commit("m2", &[], 300, "base"),
        ];
        let refs = vec![local_ref("main", "m0", true)];
        let hint = MainlineHint {
            branch_tips: vec!["m0".to_string()],
            fallback_tip: Some("m0".to_string()),
        };

        let collapsed = coarsen_graph(&raw, &refs, &hint, &CoarsenOptions::default());
        verify_ancestry_conservation(&raw, &collapsed, &refs).expect("collapsed conservation");

        // Expand only the CSM bubble m0: f2..f1 become a linear chain while m1..m2 stays collapsed.
        let mut opts = CoarsenOptions::default();
        opts.expanded_supernodes.insert("m0".to_string());
        let partial = coarsen_graph(&raw, &refs, &hint, &opts);
        assert_eq!(partial.commits[0].parent_ids, vec!["m1", "f2"]);
        verify_ancestry_conservation(&raw, &partial, &refs).expect("partial conservation");

        // Expand all supernodes: returns exact raw topology.
        opts.expanded_supernodes.insert("f2".to_string());
        opts.expanded_supernodes.insert("m1".to_string());
        let expanded = coarsen_graph(&raw, &refs, &hint, &opts);
        assert_eq!(expanded.commits.len(), raw.len());
        verify_ancestry_conservation(&raw, &expanded, &refs).expect("expanded conservation");

        // Collapse again: deterministic match with initial collapsed output.
        let recollapsed = coarsen_graph(&raw, &refs, &hint, &CoarsenOptions::default());
        assert_eq!(recollapsed.commits, collapsed.commits);
        assert_eq!(recollapsed.supernodes, collapsed.supernodes);
    }

    #[test]
    fn preserves_external_parent_in_crisscross_merge_bubble() {
        // Side branch f1 merges another unmerged branch b0 (ref-decorated).
        // f1 is absorbed into m0, but its edge to b0 must be preserved on m0.
        let raw = vec![
            commit("m0", &["m1", "f1"], 500, "Merge feat"),
            commit("f1", &["m2", "b0"], 450, "merge b0 into feat"),
            commit("b0", &["m2"], 420, "side branch tip"),
            commit("m1", &["m2"], 350, "main 1"),
            commit("m2", &[], 300, "base"),
        ];
        let refs = vec![
            local_ref("main", "m0", true),
            local_ref("other", "b0", false),
        ];
        let hint = MainlineHint {
            branch_tips: vec!["m0".to_string()],
            fallback_tip: Some("m0".to_string()),
        };

        let coarsened = coarsen_graph(&raw, &refs, &hint, &CoarsenOptions::default());
        // m0 must still reach b0 directly since f1 was absorbed and b0 is not on m0's first-parent chain.
        assert!(coarsened.commits[0].parent_ids.contains(&"b0".to_string()));
        verify_ancestry_conservation(&raw, &coarsened, &refs).expect("crisscross conservation");
    }

    #[test]
    fn property_randomized_dags_conserve_ancestry_across_partial_expansions() {
        // Deterministic LCG PRNG (zero extra dependencies) over 60 random DAGs.
        let mut seed: u64 = 0x5EED_C0A2_5E11_1234;
        let mut next_u64 = || -> u64 {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            seed
        };

        for trial in 0..60 {
            let n = 15 + (next_u64() as usize % 50);
            let mut raw = Vec::with_capacity(n);
            for i in 0..n {
                let id = format!("c{trial}_{i}");
                let mut parents = Vec::new();
                if i + 1 < n {
                    // Always have at least one parent (usually near next row) to form realistic DAGs.
                    let p0 =
                        i + 1 + (next_u64() as usize % ((n - i - 1).min(4) + 1)).min(n - i - 1);
                    parents.push(format!("c{trial}_{p0}"));
                    // ~25% chance of merge commit.
                    if next_u64() % 4 == 0 && i + 2 < n {
                        let p1 = i + 1 + (next_u64() as usize % (n - i - 1));
                        let p1_id = format!("c{trial}_{p1}");
                        if !parents.contains(&p1_id) {
                            parents.push(p1_id);
                        }
                    }
                }
                let parent_refs: Vec<&str> = parents.iter().map(String::as_str).collect();
                raw.push(commit(
                    &id,
                    &parent_refs,
                    1_700_000_000 - (i as i64) * 60,
                    "msg",
                ));
            }

            let mut refs = vec![local_ref("main", &raw[0].id, true)];
            for r in 0..3 {
                let idx = next_u64() as usize % n;
                refs.push(local_ref(&format!("b{r}"), &raw[idx].id, false));
            }
            let hint = MainlineHint {
                branch_tips: vec![raw[0].id.clone()],
                fallback_tip: Some(raw[0].id.clone()),
            };

            let full = coarsen_graph(&raw, &refs, &hint, &CoarsenOptions::default());
            verify_ancestry_conservation(&raw, &full, &refs)
                .unwrap_or_else(|e| panic!("trial {trial} full coarsening failed: {e}"));

            // Determinism check.
            let full2 = coarsen_graph(&raw, &refs, &hint, &CoarsenOptions::default());
            assert_eq!(full.commits, full2.commits);

            // Partial expansion check: expand every other supernode.
            let mut partial_opts = CoarsenOptions::default();
            for (idx, s) in full.supernodes.iter().enumerate() {
                if idx % 2 == 0 {
                    partial_opts.expanded_supernodes.insert(s.id.clone());
                }
            }
            let partial = coarsen_graph(&raw, &refs, &hint, &partial_opts);
            verify_ancestry_conservation(&raw, &partial, &refs)
                .unwrap_or_else(|e| panic!("trial {trial} partial expansion failed: {e}"));
        }
    }
}
