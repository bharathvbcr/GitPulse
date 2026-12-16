//! Commit graph ordering modes and mainline-first LIFO topological sorting.
//!
//! `git log --topo-order` groups branches into compact contiguous runs, but it
//! walks every ref tip before descending into shared ancestors. In a repository
//! with a deep unmerged remote branch, that drains hundreds or thousands of
//! unrelated commits ahead of `main` and `HEAD`, burying `HEAD` deep in the
//! window or evicting it entirely from bounded windows.
//!
//! [`GraphOrder::MainlineFirst`] solves this in two steps:
//! 1. Fetch the bounded window with `git log --date-order` so deep stale
//!    branches cannot evict recent `main`/`HEAD` commits from the window.
//! 2. Re-order the loaded window in Rust using a deterministic `O(V + E)`
//!    three-tier LIFO Kahn topological sort ([`reorder_mainline_first`]):
//!    - **Tier 0 (tip blockers)**: commits that strictly block `mainline_hint`
//!      (`branch_tips` and `fallback_tip`) from reaching in-degree 0, plus the
//!      tips themselves. This places `HEAD` and `main` at their exact
//!      topological ceiling.
//!    - **Tier 1 (mainline chain)**: commits along the first-parent mainline
//!      chain below the tips, keeping the trunk prominent whenever unblocked.
//!    - **Tier 2 (other branches)**: remaining ready commits drained in LIFO
//!      order (pushing parents in reverse so `parent_ids[0]` pops first),
//!      preserving contiguous branch runs and compact lane width without
//!      `--date-order`'s crossing explosion.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};

use crate::graph::{MainlineHint, RawCommitNode};

/// Ordering strategy for the commit graph history walk and layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphOrder {
    /// Fetch with `--date-order` and re-order in Rust with a mainline-first
    /// LIFO Kahn topological sort. Keeps `HEAD` and `main` at their
    /// topological ceiling while preserving compact contiguous branch runs.
    #[default]
    MainlineFirst,
    /// Strict `git log --topo-order` with no post-walk re-ordering.
    Topo,
    /// Strict `git log --date-order` with no post-walk re-ordering.
    Date,
    /// Strict `git log --author-date-order` with no post-walk re-ordering.
    AuthorDate,
}

impl GraphOrder {
    /// The `git log` sort-order flag corresponding to this ordering mode.
    ///
    /// [`GraphOrder::MainlineFirst`] walks with `--date-order` so deep
    /// unmerged branches cannot evict `HEAD` or `main` from bounded windows;
    /// the Rust re-order pass then restores contiguous branch runs.
    pub const fn git_log_arg(self) -> &'static str {
        match self {
            Self::MainlineFirst | Self::Date => "--date-order",
            Self::Topo => "--topo-order",
            Self::AuthorDate => "--author-date-order",
        }
    }
}

/// Pure, deterministic `O(V + E)` mainline-first LIFO Kahn topological
/// re-ordering of a loaded commit window.
///
/// Guarantees:
/// - Output is a permutation of `commits` (same length, no drops or duplicates).
/// - For every valid in-window parent edge `child -> parent`, `child` appears
///   strictly before `parent` in the output.
/// - Commits that strictly block `hint.branch_tips` or `hint.fallback_tip`
///   are drained first so `main` and `HEAD` land at their exact topological
///   ceiling.
/// - Once `main` is emitted, parents are pushed in forward order (`p0` first,
///   then merged parents) onto the LIFO stack so each merged-in branch closes
///   immediately while keeping the mainline's next first-parent directly on
///   top of older unrelated side branches.
pub fn reorder_mainline_first(
    commits: Vec<RawCommitNode>,
    hint: &MainlineHint,
) -> Vec<RawCommitNode> {
    let n = commits.len();
    if n <= 1 {
        return commits;
    }

    // First occurrence wins for duplicate ids (corrupt input), matching
    // `LaneSolver::solve_with_mainline`.
    let mut row_of: HashMap<&str, usize> = HashMap::with_capacity(n);
    for (idx, commit) in commits.iter().enumerate() {
        if !commit.id.is_empty() {
            row_of.entry(commit.id.as_str()).or_insert(idx);
        }
    }

    // Build deduplicated in-window parent edges (`parents_of[u]`), reverse
    // child adjacency (`children_of[p]`), and child counts (`in_degree[p]`).
    let mut parents_of: Vec<Vec<usize>> = Vec::with_capacity(n);
    let mut children_of: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut in_degree: Vec<usize> = vec![0; n];

    for (u, commit) in commits.iter().enumerate() {
        let mut unique_parents: Vec<usize> = Vec::with_capacity(commit.parent_ids.len());
        for parent_id in &commit.parent_ids {
            if parent_id.is_empty() {
                continue;
            }
            let Some(&p) = row_of.get(parent_id.as_str()) else {
                continue;
            };
            if p == u || unique_parents.contains(&p) {
                continue;
            }
            unique_parents.push(p);
            children_of[p].push(u);
            in_degree[p] += 1;
        }
        parents_of.push(unique_parents);
    }

    // Tier 0: all in-window commits that strictly block any hinted mainline
    // tip (`branch_tips` or `fallback_tip`), plus those tips themselves.
    let mut is_tip_blocker = vec![false; n];
    let mut queue: VecDeque<usize> = VecDeque::new();
    for id in hint
        .branch_tips
        .iter()
        .map(String::as_str)
        .chain(hint.fallback_tip.as_deref())
    {
        if id.is_empty() {
            continue;
        }
        if let Some(&idx) = row_of.get(id) {
            if !is_tip_blocker[idx] {
                is_tip_blocker[idx] = true;
                queue.push_back(idx);
            }
        }
    }
    while let Some(u) = queue.pop_front() {
        for &child in &children_of[u] {
            if !is_tip_blocker[child] {
                is_tip_blocker[child] = true;
                queue.push_back(child);
            }
        }
    }

    // Seed the two LIFO stacks in reverse input order so earlier (newer in
    // `--date-order`) ready commits sit on top and pop first.
    //
    // Tier 0 drains commits that strictly block `hint.branch_tips` or
    // `hint.fallback_tip` (plus those tips themselves) so `main` and `HEAD`
    // land at their exact topological ceiling.
    //
    // Tier 1 drains remaining ready commits in LIFO order, pushing parents in
    // forward order (`parent_ids[0]` first, merged-in parents on top) so a
    // merge's side branch is drained and closed immediately instead of
    // accumulating dozens of open lanes while walking down `main`.
    let mut tier0: Vec<usize> = Vec::new();
    let mut tier1: Vec<usize> = Vec::new();

    for i in (0..n).rev() {
        if in_degree[i] == 0 {
            if is_tip_blocker[i] {
                tier0.push(i);
            } else {
                tier1.push(i);
            }
        }
    }

    let mut order: Vec<usize> = Vec::with_capacity(n);
    let mut emitted = vec![false; n];

    while let Some(u) = tier0.pop().or_else(|| tier1.pop()) {
        if emitted[u] {
            continue;
        }
        emitted[u] = true;
        order.push(u);

        // Push newly ready parents in forward parent order (`p0` first, merged
        // parents after) so merged-in side branches sit on top of the LIFO
        // stack and close immediately before advancing further down the trunk.
        // Mainline-chain parents (`is_mainline`) are pushed BEFORE non-mainline
        // parents on merges, and on non-merges `parents_of[u]` has length 1 so
        // the branch continues straight down contiguously.
        for &p in &parents_of[u] {
            in_degree[p] -= 1;
            if in_degree[p] == 0 {
                if is_tip_blocker[p] {
                    tier0.push(p);
                } else {
                    tier1.push(p);
                }
            }
        }
    }

    // Corrupt cyclic input fallback: preserve every remaining node in input
    // order so no commit is ever dropped.
    if order.len() < n {
        for (i, was_emitted) in emitted.iter().enumerate() {
            if !was_emitted {
                order.push(i);
            }
        }
    }

    let mut slots: Vec<Option<RawCommitNode>> = commits.into_iter().map(Some).collect();
    let mut reordered = Vec::with_capacity(n);
    for idx in order {
        if let Some(node) = slots[idx].take() {
            reordered.push(node);
        }
    }
    reordered
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: &str, parents: &[&str], ts: i64) -> RawCommitNode {
        RawCommitNode {
            id: id.to_string(),
            parent_ids: parents.iter().map(|p| (*p).to_string()).collect(),
            timestamp: ts,
            author_name: "Test".to_string(),
            author_email: "test@example.com".to_string(),
            summary: format!("commit {id}"),
        }
    }

    #[test]
    fn graph_order_defaults_to_mainline_first_and_maps_git_args() {
        assert_eq!(GraphOrder::default(), GraphOrder::MainlineFirst);
        assert_eq!(GraphOrder::MainlineFirst.git_log_arg(), "--date-order");
        assert_eq!(GraphOrder::Topo.git_log_arg(), "--topo-order");
        assert_eq!(GraphOrder::Date.git_log_arg(), "--date-order");
        assert_eq!(GraphOrder::AuthorDate.git_log_arg(), "--author-date-order");
    }

    #[test]
    fn unmerged_side_branch_does_not_bury_mainline_tip() {
        // Side branch s0 -> s1 -> s2 -> base has newer timestamps than m0 -> base.
        // Mainline-first must place m0 at row 0 before draining s0..s2.
        let commits = vec![
            node("s0", &["s1"], 500),
            node("s1", &["s2"], 400),
            node("s2", &["base"], 300),
            node("m0", &["base"], 200),
            node("base", &[], 100),
        ];
        let hint = MainlineHint {
            branch_tips: vec!["m0".into()],
            fallback_tip: Some("m0".into()),
        };
        let ordered = reorder_mainline_first(commits, &hint);
        let ids: Vec<&str> = ordered.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["m0", "s0", "s1", "s2", "base"]);
    }

    #[test]
    fn strict_descendants_of_mainline_appear_before_mainline_tip() {
        // d0 -> d1 -> m0 -> base; side branch s0 -> base is unrelated.
        // Only d0 and d1 strictly block m0, so m0 lands at row 2 (topological ceiling).
        let commits = vec![
            node("s0", &["base"], 600),
            node("d0", &["d1"], 500),
            node("d1", &["m0"], 400),
            node("m0", &["base"], 300),
            node("base", &[], 100),
        ];
        let hint = MainlineHint {
            branch_tips: vec!["m0".into()],
            fallback_tip: Some("m0".into()),
        };
        let ordered = reorder_mainline_first(commits, &hint);
        let ids: Vec<&str> = ordered.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["d0", "d1", "m0", "s0", "base"]);
    }

    #[test]
    fn side_branches_drain_contiguously_in_lifo_order() {
        // Two side branches interleaved in date-order:
        // a0 (ts 60) -> a1 (ts 40) -> base
        // b0 (ts 50) -> b1 (ts 30) -> base
        let commits = vec![
            node("m0", &["base"], 70),
            node("a0", &["a1"], 60),
            node("b0", &["b1"], 50),
            node("a1", &["base"], 40),
            node("b1", &["base"], 30),
            node("base", &[], 10),
        ];
        let hint = MainlineHint {
            branch_tips: vec!["m0".into()],
            fallback_tip: None,
        };
        let ordered = reorder_mainline_first(commits, &hint);
        let ids: Vec<&str> = ordered.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["m0", "a0", "a1", "b0", "b1", "base"]);
    }

    #[test]
    fn handles_corrupt_cycles_and_duplicate_parents_without_dropping_commits() {
        let commits = vec![
            node("a", &["b", "b"], 20),
            node("b", &["a"], 10),
            node("c", &["c"], 5),
        ];
        let ordered = reorder_mainline_first(commits, &MainlineHint::default());
        let ids: Vec<&str> = ordered.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids.len(), 3);
        assert!(ids.contains(&"a") && ids.contains(&"b") && ids.contains(&"c"));
    }
}
