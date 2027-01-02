// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The order commits are listed in, and the mainline-first re-ordering.
//!
//! `git log --topo-order` keeps each branch's commits together, but it lists
//! the newest branch to its end before anything else. A long unmerged branch
//! therefore pushes `main` and `HEAD` far down the graph, or out of a bounded
//! window. That stays the default; [`GraphOrder::MainlineFirst`] is the choice
//! for a reader who wants the current branch and `main` near the top:
//!
//! 1. the window is walked with `--date-order`, so an old branch cannot push
//!    recent `main` or `HEAD` commits out of it;
//! 2. [`reorder_mainline_first`] lists what must come before those tips, the
//!    tips, and then the rest, one branch at a time.

use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};

use super::{MainlineHint, RawCommitNode};

/// The order the commit graph lists history in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphOrder {
    /// `git log --topo-order`: each branch's commits stay together.
    #[default]
    Topo,
    /// `git log --date-order`, then [`reorder_mainline_first`].
    MainlineFirst,
    /// `git log --date-order` as git lists it.
    Date,
}

impl GraphOrder {
    /// The `git log` flag that walks the window for this order.
    pub const fn git_log_arg(self) -> &'static str {
        match self {
            Self::Topo => "--topo-order",
            Self::MainlineFirst | Self::Date => "--date-order",
        }
    }
}

/// Lists `commits` with the hinted tips (`main` and `HEAD`) as early as their
/// own descendants allow, and the rest branch by branch.
///
/// The result is a permutation of the input: nothing is dropped or repeated,
/// and every child stays above its in-window parents. A cycle (corrupt input)
/// has no such order, so its commits follow in the order they came.
/// Deterministic, and linear in commits plus parent edges.
pub fn reorder_mainline_first(
    commits: Vec<RawCommitNode>,
    hint: &MainlineHint,
) -> Vec<RawCommitNode> {
    let n = commits.len();
    if n <= 1 {
        return commits;
    }

    let order = {
        // The first occurrence of a duplicate id wins, as in the lane solver.
        let mut row_of: FxHashMap<&str, usize> =
            FxHashMap::with_capacity_and_hasher(n, Default::default());
        for (row, commit) in commits.iter().enumerate() {
            if !commit.id.is_empty() {
                row_of.entry(commit.id.as_str()).or_insert(row);
            }
        }

        let mut parents_of: Vec<Vec<usize>> = Vec::with_capacity(n);
        let mut children_of: Vec<Vec<usize>> = vec![Vec::new(); n];
        // Children not listed yet; a commit is ready at zero.
        let mut waiting: Vec<usize> = vec![0; n];
        for (row, commit) in commits.iter().enumerate() {
            let mut parents: Vec<usize> = Vec::with_capacity(commit.parent_ids.len());
            for parent_id in &commit.parent_ids {
                let Some(&parent) = row_of.get(parent_id.as_str()) else {
                    continue;
                };
                if parent == row || parents.contains(&parent) {
                    continue;
                }
                parents.push(parent);
                children_of[parent].push(row);
                waiting[parent] += 1;
            }
            parents_of.push(parents);
        }

        // The hinted tips and everything that must be listed above them.
        let mut leads: Vec<bool> = vec![false; n];
        let mut queue: VecDeque<usize> = VecDeque::new();
        for id in hint
            .branch_tips
            .iter()
            .map(String::as_str)
            .chain(hint.fallback_tip.as_deref())
        {
            if let Some(&row) = row_of.get(id) {
                if !leads[row] {
                    leads[row] = true;
                    queue.push_back(row);
                }
            }
        }
        while let Some(row) = queue.pop_front() {
            for &child in &children_of[row] {
                if !leads[child] {
                    leads[child] = true;
                    queue.push_back(child);
                }
            }
        }

        // Two stacks of ready commits. Seeded in reverse, so the earliest row
        // is taken first; a parent goes on top, so a branch is followed down
        // before another one is started, and a merged branch (pushed after the
        // first parent) is finished before the walk goes on down the trunk.
        let mut lead: Vec<usize> = Vec::new();
        let mut rest: Vec<usize> = Vec::new();
        for row in (0..n).rev() {
            if waiting[row] == 0 {
                if leads[row] {
                    lead.push(row);
                } else {
                    rest.push(row);
                }
            }
        }

        let mut order: Vec<usize> = Vec::with_capacity(n);
        let mut listed: Vec<bool> = vec![false; n];
        while let Some(row) = lead.pop().or_else(|| rest.pop()) {
            listed[row] = true;
            order.push(row);
            for &parent in &parents_of[row] {
                waiting[parent] -= 1;
                if waiting[parent] == 0 {
                    if leads[parent] {
                        lead.push(parent);
                    } else {
                        rest.push(parent);
                    }
                }
            }
        }
        // A cycle never becomes ready.
        order.extend((0..n).filter(|&row| !listed[row]));
        order
    };

    let mut slots: Vec<Option<RawCommitNode>> = commits.into_iter().map(Some).collect();
    order
        .into_iter()
        .filter_map(|row| slots[row].take())
        .collect()
}

/// Ensures every in-window parent sits at a strictly greater row index than
/// its child, while preserving the incoming date order as closely as possible.
///
/// Provisional first-window walks omit `--topo-order` so Git can stream the
/// newest commits immediately without walking all of history. Under committer
/// clock skew, Git's default date priority queue can emit a parent before its
/// child; [`crate::graph::LaneSolver`] treats any parent at `row <= current`
/// as a dangling stub. Running this deterministic O((V + E) log V) Kahn pass
/// (with an O(V + E) no-op fast path when already ordered) guarantees every
/// in-window parent edge is live before lanes are solved.
///
/// The result is always a permutation of `commits`: nothing is dropped or
/// duplicated. Any cycle (corrupt input) is appended in original order.
pub fn topo_sort_in_window(commits: Vec<RawCommitNode>) -> Vec<RawCommitNode> {
    let n = commits.len();
    if n <= 1 {
        return commits;
    }

    let order = {
        let mut row_of: FxHashMap<&str, usize> =
            FxHashMap::with_capacity_and_hasher(n, Default::default());
        for (row, commit) in commits.iter().enumerate() {
            if !commit.id.is_empty() {
                row_of.entry(commit.id.as_str()).or_insert(row);
            }
        }

        let mut has_inversion = false;
        let mut parents_of: Vec<Vec<usize>> = Vec::with_capacity(n);
        // Number of in-window children not yet emitted; a commit is ready at 0.
        let mut waiting: Vec<usize> = vec![0; n];
        for (row, commit) in commits.iter().enumerate() {
            let mut parents: Vec<usize> = Vec::with_capacity(commit.parent_ids.len());
            for parent_id in &commit.parent_ids {
                let Some(&parent) = row_of.get(parent_id.as_str()) else {
                    continue;
                };
                if parent == row || parents.contains(&parent) {
                    continue;
                }
                if parent < row {
                    has_inversion = true;
                }
                parents.push(parent);
                waiting[parent] += 1;
            }
            parents_of.push(parents);
        }

        // Fast path: when no clock skew inverted a parent above its child,
        // keep the exact incoming order with zero allocation.
        if !has_inversion {
            return commits;
        }

        let mut ready: BinaryHeap<Reverse<usize>> = BinaryHeap::new();
        for (row, &deg) in waiting.iter().enumerate() {
            if deg == 0 {
                ready.push(Reverse(row));
            }
        }

        let mut order: Vec<usize> = Vec::with_capacity(n);
        let mut listed: Vec<bool> = vec![false; n];
        while let Some(Reverse(row)) = ready.pop() {
            listed[row] = true;
            order.push(row);
            for &parent in &parents_of[row] {
                waiting[parent] -= 1;
                if waiting[parent] == 0 {
                    ready.push(Reverse(parent));
                }
            }
        }
        // Append any unreached cycle nodes in original order.
        order.extend((0..n).filter(|&row| !listed[row]));
        order
    };

    let mut slots: Vec<Option<RawCommitNode>> = commits.into_iter().map(Some).collect();
    order
        .into_iter()
        .filter_map(|row| slots[row].take())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: &str, parents: &[&str]) -> RawCommitNode {
        RawCommitNode {
            id: id.to_string(),
            parent_ids: parents.iter().map(|p| (*p).to_string()).collect(),
            timestamp: 0,
            author_name: "Test".to_string(),
            author_email: "test@example.com".to_string(),
            summary: format!("commit {id}"),
        }
    }

    fn hint(tips: &[&str], head: Option<&str>) -> MainlineHint {
        MainlineHint {
            branch_tips: tips.iter().map(|t| (*t).to_string()).collect(),
            fallback_tip: head.map(String::from),
        }
    }

    fn ordered(commits: &[RawCommitNode], hint: &MainlineHint) -> Vec<String> {
        reorder_mainline_first(commits.to_vec(), hint)
            .into_iter()
            .map(|c| c.id)
            .collect()
    }

    /// Today's order is the default, on the wire too: an absent argument and
    /// `"topo"` are one request.
    #[test]
    fn topological_order_is_the_default_and_every_order_names_its_git_flag() {
        assert_eq!(GraphOrder::default(), GraphOrder::Topo);
        assert_eq!(GraphOrder::Topo.git_log_arg(), "--topo-order");
        assert_eq!(GraphOrder::MainlineFirst.git_log_arg(), "--date-order");
        assert_eq!(GraphOrder::Date.git_log_arg(), "--date-order");
        for (order, wire) in [
            (GraphOrder::Topo, "\"topo\""),
            (GraphOrder::MainlineFirst, "\"mainline_first\""),
            (GraphOrder::Date, "\"date\""),
        ] {
            assert_eq!(serde_json::to_string(&order).unwrap(), wire);
            assert_eq!(serde_json::from_str::<GraphOrder>(wire).unwrap(), order);
        }
        assert!(serde_json::from_str::<GraphOrder>("\"author_date\"").is_err());
    }

    #[test]
    fn a_long_unmerged_branch_does_not_bury_the_mainline_tip() {
        let commits = [
            node("s0", &["s1"]),
            node("s1", &["s2"]),
            node("s2", &["base"]),
            node("m0", &["base"]),
            node("base", &[]),
        ];
        assert_eq!(
            ordered(&commits, &hint(&["m0"], Some("m0"))),
            ["m0", "s0", "s1", "s2", "base"]
        );
    }

    #[test]
    fn commits_above_the_tip_stay_above_it() {
        let commits = [
            node("s0", &["base"]),
            node("d0", &["d1"]),
            node("d1", &["m0"]),
            node("m0", &["base"]),
            node("base", &[]),
        ];
        assert_eq!(
            ordered(&commits, &hint(&["m0"], None)),
            ["d0", "d1", "m0", "s0", "base"]
        );
    }

    #[test]
    fn head_on_a_branch_leads_with_the_mainline() {
        let commits = [
            node("s0", &["base"]),
            node("h0", &["base"]),
            node("m0", &["base"]),
            node("base", &[]),
        ];
        assert_eq!(
            ordered(&commits, &hint(&["m0"], Some("h0"))),
            ["h0", "m0", "s0", "base"]
        );
    }

    #[test]
    fn branches_interleaved_by_date_are_listed_one_at_a_time() {
        let commits = [
            node("m0", &["base"]),
            node("a0", &["a1"]),
            node("b0", &["b1"]),
            node("a1", &["base"]),
            node("b1", &["base"]),
            node("base", &[]),
        ];
        assert_eq!(
            ordered(&commits, &hint(&["m0"], None)),
            ["m0", "a0", "a1", "b0", "b1", "base"]
        );
    }

    #[test]
    fn cycles_duplicate_ids_and_duplicate_parents_lose_nothing() {
        let commits = [
            node("a", &["b", "b"]),
            node("b", &["a"]),
            node("c", &["c", ""]),
            node("d", &["e", "e"]),
            node("e", &["gone"]),
            node("e", &[]),
            node("", &[]),
        ];
        let mut got = ordered(&commits, &hint(&["e", "", "absent"], None));
        assert_eq!(got.len(), commits.len());
        let at = |id: &str| got.iter().position(|g| g == id).unwrap();
        assert!(at("d") < at("e"));
        got.sort();
        assert_eq!(got, ["", "a", "b", "c", "d", "e", "e"]);
        assert!(reorder_mainline_first(Vec::new(), &MainlineHint::default()).is_empty());
    }

    /// Over generated histories: a permutation, children above their parents,
    /// the same answer twice, and only ancestors-to-be above the tip.
    #[test]
    fn generated_histories_stay_topological_permutations() {
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut below = |bound: usize| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 33) as usize % bound
        };
        for case in 0..200 {
            let n = 2 + below(60);
            let commits: Vec<RawCommitNode> = (0..n)
                .map(|row| {
                    let later = n - row - 1;
                    let parents: Vec<String> = (0..below(4).min(later))
                        .map(|_| format!("c{}", row + 1 + below(later)))
                        .collect();
                    let parents: Vec<&str> = parents.iter().map(String::as_str).collect();
                    node(&format!("c{row}"), &parents)
                })
                .collect();
            let tip = format!("c{}", below(n));
            let hint = hint(&[tip.as_str()], None);
            let got = ordered(&commits, &hint);
            assert_eq!(got, ordered(&commits, &hint), "case {case}");
            let mut sorted = got.clone();
            sorted.sort();
            let mut ids: Vec<String> = commits.iter().map(|c| c.id.clone()).collect();
            ids.sort();
            assert_eq!(sorted, ids, "case {case}");

            let at = |id: &str| got.iter().position(|g| g == id).unwrap();
            let mut above: std::collections::HashSet<&str> =
                std::collections::HashSet::from([tip.as_str()]);
            // Rows are generated children first, so one pass upwards is enough.
            for commit in commits.iter().rev() {
                if commit.parent_ids.iter().any(|p| above.contains(p.as_str())) {
                    above.insert(commit.id.as_str());
                }
                for parent in &commit.parent_ids {
                    assert!(at(&commit.id) < at(parent), "case {case}");
                }
            }
            assert_eq!(at(&tip) + 1, above.len(), "case {case}: {tip} is not first");
        }
    }

    #[test]
    fn topo_sort_in_window_preserves_already_ordered_input() {
        let commits = vec![
            node("c3", &["c2"]),
            node("c2", &["c1"]),
            node("c1", &["c0"]),
            node("c0", &[]),
        ];
        let ids: Vec<String> = topo_sort_in_window(commits)
            .into_iter()
            .map(|c| c.id)
            .collect();
        assert_eq!(ids, vec!["c3", "c2", "c1", "c0"]);
    }

    #[test]
    fn topo_sort_in_window_fixes_clock_skew_parent_before_child() {
        // Parent `p` has a newer committer timestamp than child `c`, so Git's
        // default date walk emitted `p` before `c`.
        let commits = vec![
            node("p", &["root"]),
            node("side", &["root"]),
            node("c", &["p"]),
            node("root", &[]),
        ];
        let out = topo_sort_in_window(commits);
        let ids: Vec<&str> = out.iter().map(|c| c.id.as_str()).collect();
        let pos = |id: &str| ids.iter().position(|x| *x == id).unwrap();
        assert!(pos("c") < pos("p"), "child must precede parent: {ids:?}");
        assert!(pos("p") < pos("root"), "p must precede root: {ids:?}");
        assert!(pos("side") < pos("root"), "side must precede root: {ids:?}");
        // Deterministic across repeated runs.
        let out2 = topo_sort_in_window(vec![
            node("p", &["root"]),
            node("side", &["root"]),
            node("c", &["p"]),
            node("root", &[]),
        ]);
        assert_eq!(
            out.iter().map(|c| &c.id).collect::<Vec<_>>(),
            out2.iter().map(|c| &c.id).collect::<Vec<_>>()
        );
    }
}
