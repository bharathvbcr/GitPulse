//! History simplification for server-side commit filters.
//!
//! A filter that drops rows from a topologically sorted window leaves every
//! survivor naming parents that are no longer there. Git solves this for
//! path limiting by rewriting each survivor's parents to its nearest
//! surviving ancestors (`git log --parents -- path`); this module does the
//! same for the filter terms git cannot apply itself — author, sha prefix,
//! conventional type, free text — so a filtered graph stays connected and
//! the pinned mainline stays straight instead of dissolving into stubs.

use super::{RawCommitNode, UNKNOWN_PARENT};
use std::collections::{HashMap, HashSet};

/// Upper bound on rewritten parents per kept commit.
///
/// A run of dropped merges would otherwise union an unbounded number of
/// ancestors into one row; the solver allocates a column per parent, so the
/// window's width and the payload would grow with the filter instead of
/// the history. First-parent lineage always sits first and always fits, and
/// direct kept parents of a kept commit are always preserved.
pub const MAX_REWRITTEN_PARENTS: usize = 32;

/// Per-commit visited-node budget for transitive reduction so dense merge
/// trains stay near-linear in window size.
const TRANSITIVE_VISIT_LIMIT: usize = 128;

/// Keeps the commits flagged in `keep` (parallel to `commits`) and rewrites
/// each survivor's parents to its nearest surviving ancestors.
///
/// Contract, for a window sorted newest-first with parents below children:
/// - a kept parent stays as-is (and direct kept parents of a kept commit are
///   never truncated by [`MAX_REWRITTEN_PARENTS`]);
/// - a dropped parent is replaced by ITS effective parents, in order, so the
///   first rewritten parent of a survivor is the nearest survivor along its
///   first-parent chain whenever that chain reaches one;
/// - an id the window does not hold at all is ancestry past the cut, and
///   [`UNKNOWN_PARENT`] (`""`) marks a shallow boundary: both are handed on
///   through dropped commits so survivors stay dangling stubs instead of
///   posing as fake roots;
/// - an id sitting at or above the child (malformed order) carries no lineage:
///   the survivor that names it keeps it verbatim (the lane solver still draws
///   the stub) but a dropped commit never passes it on;
/// - duplicates collapse to the first mention, transitively redundant
///   inherited parents are pruned within a bounded window, and non-direct
///   rewritten parents are capped at [`MAX_REWRITTEN_PARENTS`].
///
/// A survivor whose loaded ancestors were all dropped becomes a root of the
/// filtered graph — exactly how `git log -- path` shows the oldest commit
/// touching a path. Missing `keep` entries count as dropped.
pub fn simplify_history(commits: &[RawCommitNode], keep: &[bool]) -> Vec<RawCommitNode> {
    simplify_history_reporting(commits, keep).commits
}

/// What [`simplify_history_reporting`] kept, and what the
/// [`MAX_REWRITTEN_PARENTS`] cap made it leave out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Simplified {
    pub commits: Vec<RawCommitNode>,
    /// Surviving commits whose ancestry lost at least one parent link to the
    /// cap, directly or by inheriting it from a dropped commit that had.
    pub capped_commits: usize,
    /// Parent links the cap discarded while computing those lists: a lower
    /// bound, since a link dropped from a dropped commit's list is counted
    /// once however many survivors would have inherited it. Only losses on
    /// rows reachable from kept survivors are counted.
    pub parents_dropped: usize,
}

impl Simplified {
    /// The sentence that tells a reader the filtered graph is missing edges,
    /// or `None` when nothing was cut.
    pub fn notice(&self) -> Option<String> {
        (self.capped_commits > 0).then(|| {
            format!(
                "This filter joined more than {MAX_REWRITTEN_PARENTS} ancestors onto {} commit{}; \
                 at least {} parent link{} beyond that limit {} not drawn, so those rows show \
                 fewer connections than the history has.",
                self.capped_commits,
                if self.capped_commits == 1 { "" } else { "s" },
                self.parents_dropped,
                if self.parents_dropped == 1 { "" } else { "s" },
                if self.parents_dropped == 1 {
                    "is"
                } else {
                    "are"
                },
            )
        })
    }
}

/// [`simplify_history`], also saying what the parent cap dropped: the cap
/// protects the solver's width and the payload size, but it used to cut
/// ancestry links without a word, so a filtered graph looked complete.
pub fn simplify_history_reporting(commits: &[RawCommitNode], keep: &[bool]) -> Simplified {
    let n = commits.len();
    let kept = |i: usize| keep.get(i).copied().unwrap_or(false);
    let mut row_of: HashMap<&str, usize> = HashMap::with_capacity(n);
    for (i, commit) in commits.iter().enumerate() {
        // First mention wins, matching the lane solver's own row index;
        // empty ids are never addressable rows.
        if !commit.id.is_empty() {
            row_of.entry(commit.id.as_str()).or_insert(i);
        }
    }

    // Effective parents per row, resolved bottom-up: every in-window parent
    // sits below its child, so a dropped parent's list is final by the time
    // its children ask for it.
    let mut effective: Vec<Vec<String>> = vec![Vec::new(); n];
    // Rows whose list lost a link to the cap, themselves or by inheritance.
    let mut capped: Vec<bool> = vec![false; n];
    // Direct cap losses suffered at each row (summed later only for rows
    // reachable from at least one kept survivor).
    let mut row_lost: Vec<usize> = vec![0; n];

    for i in (0..n).rev() {
        let mut candidates: Vec<String> = Vec::new();
        let mut direct_kept: Vec<bool> = Vec::new();
        let mut seen: HashMap<String, usize> = HashMap::new();

        let mut push_candidate = |id: &str, is_direct_kept: bool| {
            if let Some(&pos) = seen.get(id) {
                if is_direct_kept {
                    direct_kept[pos] = true;
                }
            } else {
                let pos = candidates.len();
                let owned = id.to_string();
                seen.insert(owned.clone(), pos);
                candidates.push(owned);
                direct_kept.push(is_direct_kept);
            }
        };

        for parent in &commits[i].parent_ids {
            if parent == UNKNOWN_PARENT {
                // Shallow boundary sentinel: propagate through dropped commits
                // so filtered shallow descendants stay dangling stubs, and
                // deduplicate so at most one sentinel is emitted per row.
                push_candidate(UNKNOWN_PARENT, false);
                continue;
            }
            match row_of.get(parent.as_str()) {
                Some(&row) if row > i => {
                    if kept(row) {
                        push_candidate(parent, kept(i));
                    } else {
                        capped[i] |= capped[row];
                        for inherited in &effective[row] {
                            push_candidate(inherited, false);
                        }
                    }
                }
                Some(_) => {
                    // Malformed back-edge (parent at or above child): never
                    // propagate through dropped commits, but keep verbatim on
                    // a kept row so the solver draws its stub.
                    if kept(i) {
                        push_candidate(parent, false);
                    }
                }
                None => {
                    // Ancestry past the window is real and travels through
                    // dropped commits.
                    push_candidate(parent, false);
                }
            }
        }

        // Bounded transitive reduction before capping: prune inherited
        // non-first-parent candidates already reachable as proper ancestors of
        // another candidate, while always preserving index 0 (first-parent
        // lineage) and every direct kept parent of a kept commit.
        if candidates.len() > 1 {
            let max_target_row = candidates
                .iter()
                .enumerate()
                .skip(1)
                .filter(|&(idx, _)| !direct_kept[idx])
                .filter_map(|(_, id)| row_of.get(id.as_str()).copied())
                .max();
            if let Some(max_target_row) = max_target_row {
                let mut visited: HashSet<usize> = HashSet::new();
                let mut stack: Vec<usize> = Vec::new();
                for cand in &candidates {
                    if let Some(&c_row) = row_of.get(cand.as_str()) {
                        for p in &effective[c_row] {
                            if let Some(&p_row) = row_of.get(p.as_str()) {
                                if p_row > c_row && p_row <= max_target_row {
                                    stack.push(p_row);
                                }
                            }
                        }
                    }
                }
                while let Some(r) = stack.pop() {
                    if !visited.insert(r) {
                        continue;
                    }
                    if visited.len() >= TRANSITIVE_VISIT_LIMIT {
                        break;
                    }
                    for gp in &effective[r] {
                        if let Some(&gp_row) = row_of.get(gp.as_str()) {
                            if gp_row > r && gp_row <= max_target_row && !visited.contains(&gp_row)
                            {
                                stack.push(gp_row);
                            }
                        }
                    }
                }
                if !visited.is_empty() {
                    let mut reduced_candidates = Vec::with_capacity(candidates.len());
                    let mut reduced_direct = Vec::with_capacity(direct_kept.len());
                    for (idx, (cand, is_direct)) in
                        candidates.into_iter().zip(direct_kept).enumerate()
                    {
                        let redundant = idx > 0
                            && !is_direct
                            && row_of
                                .get(cand.as_str())
                                .is_some_and(|r| visited.contains(r));
                        if !redundant {
                            reduced_candidates.push(cand);
                            reduced_direct.push(is_direct);
                        }
                    }
                    candidates = reduced_candidates;
                    direct_kept = reduced_direct;
                }
            }
        }

        let mut parents: Vec<String> =
            Vec::with_capacity(candidates.len().min(MAX_REWRITTEN_PARENTS));
        let mut lost = 0usize;
        for (cand, is_direct) in candidates.into_iter().zip(direct_kept) {
            if is_direct || parents.len() < MAX_REWRITTEN_PARENTS {
                parents.push(cand);
            } else {
                lost += 1;
            }
        }
        if lost > 0 {
            capped[i] = true;
            row_lost[i] = lost;
        }
        effective[i] = parents;
    }

    // Sum cap losses only for rows reachable from kept survivors along dropped
    // parent chains, so uninherited cap losses on dead branches do not inflate
    // `parents_dropped`.
    let mut reachable_from_kept = vec![false; n];
    for i in 0..n {
        if kept(i) {
            reachable_from_kept[i] = true;
        }
        if reachable_from_kept[i] {
            for parent in &commits[i].parent_ids {
                if let Some(&row) = row_of.get(parent.as_str()) {
                    if row > i && !kept(row) {
                        reachable_from_kept[row] = true;
                    }
                }
            }
        }
    }

    let capped_commits = (0..n).filter(|&i| kept(i) && capped[i]).count();
    let parents_dropped: usize = (0..n)
        .filter(|&i| reachable_from_kept[i])
        .map(|i| row_lost[i])
        .sum();
    let commits = commits
        .iter()
        .enumerate()
        .filter(|(i, _)| kept(*i))
        .map(|(i, commit)| RawCommitNode {
            parent_ids: std::mem::take(&mut effective[i]),
            ..commit.clone()
        })
        .collect();
    Simplified {
        commits,
        capped_commits,
        parents_dropped,
    }
}

/// Metadata for one collapsed interior degree-1 linear run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinearRun {
    /// Synthetic marker id emitted in [`CollapsedRuns::commits`].
    pub marker_id: String,
    /// Original commit ids collapsed into this marker, newest-first.
    pub commit_ids: Vec<String>,
}

/// Result of [`collapse_linear_runs`]: the compacted commit list plus metadata
/// for each collapsed run so callers can expand or inspect them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollapsedRuns {
    pub commits: Vec<RawCommitNode>,
    pub runs: Vec<LinearRun>,
}

/// Opt-in linear-run collapser for callers that want compact topology views.
///
/// Maximal chains of at least `min_run_len` (clamped to at least 2) interior,
/// unlabelled, degree-1 commits (in-degree 1, out-degree 1 to an in-window
/// parent, and not present in `labelled`) are collapsed into a single
/// synthetic run marker node while preserving topological order and parent
/// connectivity. Default 1:1 graph assembly does not call this helper.
pub fn collapse_linear_runs(
    commits: &[RawCommitNode],
    labelled: &HashSet<&str>,
    min_run_len: usize,
) -> CollapsedRuns {
    let n = commits.len();
    let threshold = min_run_len.max(2);
    if n < threshold {
        return CollapsedRuns {
            commits: commits.to_vec(),
            runs: Vec::new(),
        };
    }

    let mut row_of: HashMap<&str, usize> = HashMap::with_capacity(n);
    for (i, commit) in commits.iter().enumerate() {
        if !commit.id.is_empty() {
            row_of.entry(commit.id.as_str()).or_insert(i);
        }
    }

    let mut in_degree = vec![0usize; n];
    let mut unique_child: Vec<Option<usize>> = vec![None; n];
    for (i, commit) in commits.iter().enumerate() {
        for parent in &commit.parent_ids {
            if let Some(&p_row) = row_of.get(parent.as_str()) {
                if p_row > i {
                    in_degree[p_row] += 1;
                    unique_child[p_row] = if in_degree[p_row] == 1 { Some(i) } else { None };
                }
            }
        }
    }

    let single_parent_row = |i: usize| -> Option<usize> {
        if commits[i].parent_ids.len() != 1 {
            return None;
        }
        row_of
            .get(commits[i].parent_ids[0].as_str())
            .copied()
            .filter(|&p| p > i)
    };

    let collapsible: Vec<bool> = (0..n)
        .map(|i| {
            !commits[i].id.is_empty()
                && !labelled.contains(commits[i].id.as_str())
                && in_degree[i] == 1
                && single_parent_row(i).is_some()
        })
        .collect();

    let mut dropped = vec![false; n];
    let mut marker_at: Vec<Option<RawCommitNode>> = vec![None; n];
    let mut id_remap: HashMap<String, String> = HashMap::new();
    let mut runs: Vec<LinearRun> = Vec::new();

    for head in 0..n {
        if !collapsible[head] {
            continue;
        }
        // Only begin a run at the top of a maximal collapsible chain.
        if unique_child[head].is_some_and(|c| collapsible[c]) {
            continue;
        }
        let mut chain = Vec::new();
        let mut curr = head;
        while collapsible[curr] {
            chain.push(curr);
            let Some(next) = single_parent_row(curr) else {
                break;
            };
            curr = next;
        }
        if chain.len() < threshold {
            continue;
        }
        let tail = *chain.last().expect("non-empty chain");
        let base_marker = format!("run:{}..{}", commits[head].id, commits[tail].id);
        let marker_id = if row_of.contains_key(base_marker.as_str()) {
            format!("{base_marker}:{head}")
        } else {
            base_marker
        };
        let commit_ids: Vec<String> = chain.iter().map(|&r| commits[r].id.clone()).collect();
        id_remap.insert(commits[head].id.clone(), marker_id.clone());
        for &r in &chain[1..] {
            dropped[r] = true;
        }
        marker_at[head] = Some(RawCommitNode {
            id: marker_id.clone(),
            parent_ids: commits[tail].parent_ids.clone(),
            timestamp: commits[head].timestamp,
            author_name: commits[head].author_name.clone(),
            author_email: commits[head].author_email.clone(),
            summary: format!("Collapsed {} linear commits", chain.len()),
        });
        runs.push(LinearRun {
            marker_id,
            commit_ids,
        });
    }

    if runs.is_empty() {
        return CollapsedRuns {
            commits: commits.to_vec(),
            runs,
        };
    }

    let mut out = Vec::with_capacity(n);
    for (i, commit) in commits.iter().enumerate() {
        if dropped[i] {
            continue;
        }
        if let Some(marker) = marker_at[i].take() {
            out.push(marker);
            continue;
        }
        let mut cloned = commit.clone();
        for p in &mut cloned.parent_ids {
            if let Some(remapped) = id_remap.get(p.as_str()) {
                *p = remapped.clone();
            }
        }
        out.push(cloned);
    }

    CollapsedRuns { commits: out, runs }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: &str, parents: &[&str]) -> RawCommitNode {
        RawCommitNode {
            id: id.to_string(),
            parent_ids: parents.iter().map(|p| p.to_string()).collect(),
            timestamp: 1,
            author_name: "dev".to_string(),
            author_email: "dev@example.com".to_string(),
            summary: format!("commit {id}"),
        }
    }

    fn parents_of<'a>(rows: &'a [RawCommitNode], id: &str) -> &'a [String] {
        &rows
            .iter()
            .find(|c| c.id == id)
            .expect("kept commit")
            .parent_ids
    }

    fn ids(rows: &[RawCommitNode]) -> Vec<&str> {
        rows.iter().map(|c| c.id.as_str()).collect()
    }

    #[test]
    fn keeping_everything_is_the_identity() {
        let commits = vec![
            node("a", &["b", "c"]),
            node("b", &["d"]),
            node("c", &["d"]),
            node("d", &[]),
        ];
        let keep = vec![true; commits.len()];
        assert_eq!(simplify_history(&commits, &keep), commits);
    }

    #[test]
    fn keeping_nothing_is_empty_and_missing_flags_count_as_dropped() {
        let commits = vec![node("a", &["b"]), node("b", &[])];
        assert!(simplify_history(&commits, &[false, false]).is_empty());
        // A short mask drops the unflagged tail rather than panicking.
        let rows = simplify_history(&commits, &[true]);
        assert_eq!(ids(&rows), vec!["a"]);
        assert!(
            parents_of(&rows, "a").is_empty(),
            "dropped parent leaves a root"
        );
    }

    #[test]
    fn a_dropped_middle_commit_relinks_child_to_grandparent() {
        let commits = vec![
            node("a", &["b"]),
            node("b", &["c"]),
            node("c", &["d"]),
            node("d", &[]),
        ];
        let rows = simplify_history(&commits, &[true, false, false, true]);
        assert_eq!(ids(&rows), vec!["a", "d"]);
        assert_eq!(parents_of(&rows, "a"), ["d"]);
    }

    #[test]
    fn a_dropped_merge_hands_its_parents_on_first_parent_first() {
        // m (kept) -> x (dropped merge of [p, q]) ; p -> r ; q -> r ; all kept but x.
        let commits = vec![
            node("m", &["x"]),
            node("x", &["p", "q"]),
            node("p", &["r"]),
            node("q", &["r"]),
            node("r", &[]),
        ];
        let rows = simplify_history(&commits, &[true, false, true, true, true]);
        assert_eq!(parents_of(&rows, "m"), ["p", "q"]);
        // Dropping p as well pulls r in through p's slot, and q's own edge to
        // r collapses onto it instead of duplicating.
        let rows = simplify_history(&commits, &[true, false, false, false, true]);
        assert_eq!(parents_of(&rows, "m"), ["r"]);
    }

    #[test]
    fn the_first_rewritten_parent_is_the_nearest_survivor_on_the_first_parent_chain() {
        // Main chain m0 -> m1 -> m2 -> m3 with a feature f merged at m0.
        let commits = vec![
            node("m0", &["m1", "f"]),
            node("f", &["m2"]),
            node("m1", &["m2"]),
            node("m2", &["m3"]),
            node("m3", &[]),
        ];
        // Drop m1 and m2: m0's FIRST parent must be m3 (main's lineage), with
        // the merged feature still second; f relinks onto m3 as well.
        let rows = simplify_history(&commits, &[true, true, false, false, true]);
        assert_eq!(parents_of(&rows, "m0"), ["m3", "f"]);
        assert_eq!(parents_of(&rows, "f"), ["m3"]);
    }

    #[test]
    fn unknown_parent_propagates_while_malformed_back_edges_do_not() {
        let commits = vec![
            node("a", &["b", "ghost"]),
            node("b", &[UNKNOWN_PARENT, "ghost", "c"]),
            node("c", &["a"]), // malformed: parent above the child
        ];
        let rows = simplify_history(&commits, &[true, false, true]);
        // Through dropped b, a inherits the shallow boundary sentinel (""),
        // the out-of-window ghost, and c; a's own ghost collapses as a dup.
        assert_eq!(parents_of(&rows, "a"), [UNKNOWN_PARENT, "ghost", "c"]);
        // c's malformed back-edge is its own, so it stays verbatim on kept c.
        assert_eq!(parents_of(&rows, "c"), ["a"]);
        // With c dropped too, c's malformed back-edge is NOT handed on: a
        // keeps the shallow sentinel and real past-window ancestor only.
        let rows = simplify_history(&commits, &[true, false, false]);
        assert_eq!(parents_of(&rows, "a"), [UNKNOWN_PARENT, "ghost"]);
    }

    #[test]
    fn multiple_dropped_shallow_boundaries_emit_at_most_one_unknown_parent() {
        let commits = vec![
            node("m", &["s1", "s2"]),
            node("s1", &[UNKNOWN_PARENT]),
            node("s2", &[UNKNOWN_PARENT]),
        ];
        let rows = simplify_history(&commits, &[true, false, false]);
        assert_eq!(parents_of(&rows, "m"), [UNKNOWN_PARENT]);
    }

    #[test]
    fn transitive_reduction_prunes_redundant_inherited_ancestors() {
        // top (kept) -> m1 (dropped) -> [a, m2]
        // a (kept) -> b (kept) -> c (kept)
        // m2 (dropped) -> [b, c]
        let commits = vec![
            node("top", &["m1"]),
            node("m1", &["a", "m2"]),
            node("m2", &["b", "c"]),
            node("a", &["b"]),
            node("b", &["c"]),
            node("c", &[]),
        ];
        let rows = simplify_history(&commits, &[true, false, false, true, true, true]);
        assert_eq!(parents_of(&rows, "top"), ["a"]);
    }

    #[test]
    fn kept_octopus_merge_preserves_all_direct_kept_parents() {
        let parent_names: Vec<String> = (0..MAX_REWRITTEN_PARENTS + 8)
            .map(|i| format!("p{i:02}"))
            .collect();
        let parent_refs: Vec<&str> = parent_names.iter().map(String::as_str).collect();
        let mut commits = vec![
            node("octo", &parent_refs),
            node("dropped_unrelated", &["p00"]),
        ];
        commits.extend(parent_names.iter().map(|p| node(p, &[])));
        let mut keep = vec![true; commits.len()];
        keep[1] = false;

        let result = simplify_history_reporting(&commits, &keep);
        assert_eq!(
            parents_of(&result.commits, "octo").len(),
            MAX_REWRITTEN_PARENTS + 8
        );
        assert_eq!(result.capped_commits, 0);
        assert_eq!(result.parents_dropped, 0);
        assert_eq!(result.notice(), None);
    }

    #[test]
    fn uninherited_cap_losses_on_dropped_branches_do_not_inflate_parents_dropped() {
        let beyond: Vec<String> = (0..MAX_REWRITTEN_PARENTS + 5)
            .map(|n| format!("beyond{n}"))
            .collect();
        let refs: Vec<&str> = beyond.iter().map(String::as_str).collect();
        let commits = vec![
            node("kept_tip", &["kept_base"]),
            node("dead_dropped_hub", &refs),
            node("kept_base", &[]),
        ];
        let result = simplify_history_reporting(&commits, &[true, false, true]);
        assert_eq!(result.capped_commits, 0);
        assert_eq!(result.parents_dropped, 0);
        assert_eq!(result.notice(), None);
    }

    #[test]
    fn collapse_linear_runs_compacts_unlabelled_interior_chains_only() {
        // tip -> a -> b -> c -> base, with no labels on a, b, c.
        let commits = vec![
            node("tip", &["a"]),
            node("a", &["b"]),
            node("b", &["c"]),
            node("c", &["base"]),
            node("base", &[]),
        ];
        let collapsed = collapse_linear_runs(&commits, &HashSet::new(), 2);
        assert_eq!(collapsed.runs.len(), 1);
        assert_eq!(collapsed.runs[0].commit_ids, vec!["a", "b", "c"]);
        assert_eq!(collapsed.commits.len(), 3);
        assert_eq!(collapsed.commits[0].id, "tip");
        assert_eq!(
            collapsed.commits[0].parent_ids,
            [collapsed.runs[0].marker_id.clone()]
        );
        assert_eq!(collapsed.commits[1].id, collapsed.runs[0].marker_id);
        assert_eq!(collapsed.commits[1].parent_ids, ["base"]);
        assert_eq!(collapsed.commits[2].id, "base");

        // Labelling `b` splits the chain so neither side reaches min_run_len = 2.
        let mut labelled = HashSet::new();
        labelled.insert("b");
        let uncollapsed = collapse_linear_runs(&commits, &labelled, 2);
        assert!(uncollapsed.runs.is_empty());
        assert_eq!(uncollapsed.commits, commits);
    }

    /// The has_more cut: a survivor whose dropped parent continues past the
    /// window ends in a stub to that parent, never as a fake root.
    #[test]
    fn a_dropped_parent_past_the_window_leaves_a_stub_not_a_root() {
        let commits = vec![node("a", &["b"]), node("b", &["older"])];
        let rows = simplify_history(&commits, &[true, false]);
        assert_eq!(parents_of(&rows, "a"), ["older"]);
    }

    #[test]
    fn rewritten_parents_are_capped_with_first_parent_lineage_kept() {
        // top -> hub (dropped) -> 40 kept leaves; hub's first parent is leaf_00.
        let leaves: Vec<String> = (0..40).map(|i| format!("leaf_{i:02}")).collect();
        let mut commits = vec![
            node("top", &["hub"]),
            node(
                "hub",
                &leaves.iter().map(String::as_str).collect::<Vec<_>>(),
            ),
        ];
        commits.extend(leaves.iter().map(|l| node(l, &[])));
        let mut keep = vec![true; commits.len()];
        keep[1] = false;
        let rows = simplify_history(&commits, &keep);
        let top = parents_of(&rows, "top");
        assert_eq!(top.len(), MAX_REWRITTEN_PARENTS);
        assert_eq!(top[0], "leaf_00");
        assert_eq!(
            top[MAX_REWRITTEN_PARENTS - 1],
            format!("leaf_{:02}", MAX_REWRITTEN_PARENTS - 1)
        );
    }

    #[test]
    fn duplicate_ids_resolve_to_the_first_mention() {
        let commits = vec![
            node("a", &["b"]),
            node("b", &["c"]),
            node("b", &["x"]),
            node("c", &[]),
        ];
        let rows = simplify_history(&commits, &[true, false, false, true]);
        assert_eq!(
            parents_of(&rows, "a"),
            ["c"],
            "the first b (parent c) is the one that counts"
        );
    }

    /// A survivor whose ancestry exceeds the cap is reported, not silently cut.
    #[test]
    fn the_parent_cap_says_what_it_dropped() {
        let beyond: Vec<String> = (0..MAX_REWRITTEN_PARENTS + 8)
            .map(|n| format!("beyond{n}"))
            .collect();
        let refs: Vec<&str> = beyond.iter().map(String::as_str).collect();
        let commits = vec![node("k", &refs)];

        let result = simplify_history_reporting(&commits, &[true]);
        assert_eq!(result.commits[0].parent_ids.len(), MAX_REWRITTEN_PARENTS);
        assert_eq!(result.capped_commits, 1);
        assert_eq!(result.parents_dropped, 8);
        let notice = result.notice().expect("a cut must be said");
        assert!(notice.contains("8 parent links"), "{notice}");

        // Under the cap, or only duplicates collapsed: nothing to say.
        let within = simplify_history_reporting(&[node("k", &["a", "a", "b"])], &[true]);
        assert_eq!(within.notice(), None);
        assert_eq!(within.parents_dropped, 0);
    }

    /// A dropped commit's truncated list is inherited by the survivor above it.
    #[test]
    fn a_cut_inherited_through_a_dropped_commit_is_reported_on_the_survivor() {
        let beyond: Vec<String> = (0..MAX_REWRITTEN_PARENTS + 3)
            .map(|n| format!("beyond{n}"))
            .collect();
        let refs: Vec<&str> = beyond.iter().map(String::as_str).collect();
        let commits = vec![node("top", &["mid"]), node("mid", &refs)];

        let result = simplify_history_reporting(&commits, &[true, false]);
        assert_eq!(result.commits.len(), 1);
        assert_eq!(result.capped_commits, 1, "{result:?}");
        assert!(result.parents_dropped >= 3);
    }
}
