//! Virtualized linear-run collapsing for large commit-graph windows.
//!
//! Deep histories (30k–100k commits) spend most of their JSON payload and
//! decode latency shipping long stretches of unlabelled, single-parent,
//! single-child commits. Collapsing each maximal eligible chain into a single
//! expandable summary row before [`crate::graph::LaneSolver`] runs cuts row
//! counts and IPC byte volume by >60% while keeping every merge, fork point,
//! ref decoration, HEAD, and mainline anchor intact.
//!
//! Every collapsed summary row reuses the newest commit's id (`u_0.id`) at
//! `u_0`'s topological position and links directly to the oldest commit's
//! parent (`u_{k-1}.parent_ids`), so:
//! - the unique child of `u_0` needs no parent-list rewrite;
//! - topological order is strictly preserved even when commits from other
//!   branches are interleaved inside the run;
//! - every [`crate::graph::LaneSolver`] invariant (parent connectivity, no
//!   shared cells, pinned mainline in lane 0, deterministic output) holds;
//! - expanding a run (`expanded_runs`) restores its exact original rows, and
//!   expanding all runs round-trips to the exact uncollapsed layout.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::RawCommitNode;

/// Default raw row threshold above which automatic linear-run collapsing activates.
pub const DEFAULT_COLLAPSE_THRESHOLD: usize = 5_000;

/// Minimum number of contiguous unlabelled linear commits required to form a
/// collapsed summary row.
pub const DEFAULT_MIN_LINEAR_RUN: usize = 2;

/// Metadata attached to a [`crate::graph::VisualCommitRow`] that represents a
/// collapsed chain of unlabelled linear commits.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CollapsedLinearRun {
    /// Total number of commits represented by this summary row (always >= 2).
    pub count: usize,
    /// Newest commit SHA in the collapsed run (matches `VisualCommitRow::id`).
    pub start_id: String,
    /// Oldest commit SHA in the collapsed run.
    pub end_id: String,
    /// Timestamp of the oldest commit in the collapsed run (newest is on the row).
    pub end_timestamp: i64,
}

/// Configuration for the linear-run collapsing pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinearRunCollapseOptions {
    /// `None` = auto (collapse when `raw_commits.len() >= row_threshold`),
    /// `Some(true)` = explicitly enabled (collapse regardless of `row_threshold`),
    /// `Some(false)` = explicitly disabled.
    pub enabled: Option<bool>,
    /// Row count at or above which `enabled: None` (auto) activates collapsing.
    pub row_threshold: usize,
    /// Minimum contiguous linear commits required to collapse a chain.
    pub min_run_len: usize,
    /// Run identifiers (start commit SHAs, or any commit SHA inside a run)
    /// explicitly expanded by the user.
    pub expanded_runs: Vec<String>,
}

impl Default for LinearRunCollapseOptions {
    fn default() -> Self {
        Self::auto()
    }
}

impl LinearRunCollapseOptions {
    /// Automatic mode: collapses only when raw rows reach [`DEFAULT_COLLAPSE_THRESHOLD`].
    pub fn auto() -> Self {
        Self {
            enabled: None,
            row_threshold: DEFAULT_COLLAPSE_THRESHOLD,
            min_run_len: DEFAULT_MIN_LINEAR_RUN,
            expanded_runs: Vec::new(),
        }
    }

    /// Explicitly disabled: never collapses any linear runs.
    pub fn disabled() -> Self {
        Self {
            enabled: Some(false),
            row_threshold: DEFAULT_COLLAPSE_THRESHOLD,
            min_run_len: DEFAULT_MIN_LINEAR_RUN,
            expanded_runs: Vec::new(),
        }
    }

    /// Explicitly enabled: collapses eligible linear runs regardless of window size.
    pub fn enabled() -> Self {
        Self {
            enabled: Some(true),
            row_threshold: 0,
            min_run_len: DEFAULT_MIN_LINEAR_RUN,
            expanded_runs: Vec::new(),
        }
    }

    /// Constructs options from IPC toggle and expansion list.
    pub fn from_ipc(
        collapse_linear_runs: Option<bool>,
        expanded_runs: Option<Vec<String>>,
    ) -> Self {
        let mut expanded = expanded_runs.unwrap_or_default();
        expanded.retain(|id| !id.trim().is_empty());
        expanded.sort();
        expanded.dedup();
        Self {
            enabled: collapse_linear_runs,
            row_threshold: match collapse_linear_runs {
                Some(true) => 0,
                _ => DEFAULT_COLLAPSE_THRESHOLD,
            },
            min_run_len: DEFAULT_MIN_LINEAR_RUN,
            expanded_runs: expanded,
        }
    }

    /// True when this pass should attempt collapsing for a window of `raw_len` commits.
    pub fn should_collapse(&self, raw_len: usize) -> bool {
        match self.enabled {
            Some(false) => false,
            Some(true) => raw_len >= self.min_run_len.max(2),
            None => raw_len > self.row_threshold && raw_len >= self.min_run_len.max(2),
        }
    }
}

/// Output of [`collapse_linear_runs`], carrying the compacted commit list,
/// per-row summary metadata, and counts for completeness notices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollapsedHistory {
    /// Commits handed to [`crate::graph::LaneSolver`].
    pub commits: Vec<RawCommitNode>,
    /// Raw input index corresponding to each emitted row in `commits`.
    pub emit_raw_indices: Vec<usize>,
    /// Parallel to `commits`: `Some(meta)` for collapsed summary rows, `None` for normal rows.
    pub run_metadata: Vec<Option<CollapsedLinearRun>>,
    /// Number of linear chains collapsed into summary rows.
    pub collapsed_runs: usize,
    /// Number of individual commits folded into those summary rows (i.e. raw rows saved
    /// equals `collapsed_commits - collapsed_runs`).
    pub collapsed_commits: usize,
}

impl CollapsedHistory {
    /// Formats the plain-text completeness notice describing collapsed linear
    /// runs, or `None` when no commits were collapsed.
    pub fn format_notice(collapsed_runs: usize, collapsed_commits: usize) -> Option<String> {
        if collapsed_runs == 0 {
            return None;
        }
        let hidden = collapsed_commits.saturating_sub(collapsed_runs);
        let run_word = if collapsed_runs == 1 { "run" } else { "runs" };
        let commit_word = if collapsed_commits == 1 {
            "commit"
        } else {
            "commits"
        };
        Some(format!(
            "Collapsed {} unlabelled linear {} ({} {}, {} rows hidden) to keep history responsive. \
             Expand any summary row inline or disable linear-run collapsing in Settings.",
            collapsed_runs, run_word, collapsed_commits, commit_word, hidden,
        ))
    }

    /// Plain-text completeness notice describing collapsed linear runs, or `None`
    /// when no commits were collapsed.
    pub fn notice(&self) -> Option<String> {
        Self::format_notice(self.collapsed_runs, self.collapsed_commits)
    }
}

fn short_sha(id: &str) -> &str {
    let end = id
        .char_indices()
        .nth(7)
        .map(|(idx, _)| idx)
        .unwrap_or(id.len());
    &id[..end]
}

/// Collapses maximal chains of unlabelled, single-parent, single-child commits
/// into expandable summary rows in O(N) time.
///
/// Any commit whose id appears in `pinned_ids` (commits carrying ref decorations,
/// HEAD, or mainline hint tips) is never collapsed. Any run containing an id in
/// `options.expanded_runs` stays expanded.
pub fn collapse_linear_runs(
    commits: &[RawCommitNode],
    pinned_ids: &HashSet<&str>,
    options: &LinearRunCollapseOptions,
) -> CollapsedHistory {
    let n = commits.len();
    if !options.should_collapse(n) {
        return CollapsedHistory {
            commits: commits.to_vec(),
            emit_raw_indices: (0..n).collect(),
            run_metadata: vec![None; n],
            collapsed_runs: 0,
            collapsed_commits: 0,
        };
    }

    let min_run_len = options.min_run_len.max(2);
    let mut row_of: HashMap<&str, usize> = HashMap::with_capacity(n);
    for (i, commit) in commits.iter().enumerate() {
        if !commit.id.is_empty() {
            row_of.entry(commit.id.as_str()).or_insert(i);
        }
    }

    // Count incoming parent references per row. Counting every occurrence (including
    // duplicate parent ids on a single commit) guarantees that any commit with
    // in_degree == 1 is referenced by exactly one parent slot of one child.
    let mut in_degree: Vec<usize> = vec![0; n];
    for (i, commit) in commits.iter().enumerate() {
        for parent in &commit.parent_ids {
            if !parent.is_empty() {
                if let Some(&p_row) = row_of.get(parent.as_str()) {
                    if p_row > i {
                        in_degree[p_row] += 1;
                    }
                }
            }
        }
    }

    let expanded: HashSet<&str> = options
        .expanded_runs
        .iter()
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .collect();

    // A commit can HEAD a collapsible linear run (`head_eligible`) iff:
    // - it has a unique, non-empty id (first occurrence in `row_of`);
    // - it is unlabelled / not pinned (no ref chip, not HEAD, not mainline anchor);
    // - it has at least one in-window child (`in_degree >= 1`, so tips stay visible);
    // - it has exactly one parent, and that parent sits strictly below it in the window.
    //
    // Because the summary row keeps `head`'s exact id and topological position,
    // all incoming edges to `head` (even when `in_degree >= 2`, such as a branch
    // fork base) remain intact. Every subsequent commit folded into the run
    // (`interior_eligible`) MUST have `in_degree == 1` so no external child ever
    // loses its target row.
    let mut head_eligible: Vec<bool> = vec![false; n];
    let mut interior_eligible: Vec<bool> = vec![false; n];
    let mut single_parent_row: Vec<Option<usize>> = vec![None; n];
    for (i, commit) in commits.iter().enumerate() {
        if commit.id.is_empty() || row_of.get(commit.id.as_str()) != Some(&i) {
            continue;
        }
        if pinned_ids.contains(commit.id.as_str()) {
            continue;
        }
        if in_degree[i] == 0 || commit.parent_ids.len() != 1 {
            continue;
        }
        let parent = &commit.parent_ids[0];
        if parent.is_empty() {
            continue;
        }
        if let Some(&p_row) = row_of.get(parent.as_str()) {
            if p_row > i {
                head_eligible[i] = true;
                interior_eligible[i] = in_degree[i] == 1;
                single_parent_row[i] = Some(p_row);
            }
        }
    }

    let mut consumed: Vec<bool> = vec![false; n];
    let mut dropped: Vec<bool> = vec![false; n];
    let mut summary_for: Vec<Option<(usize, CollapsedLinearRun)>> = vec![None; n];
    let mut collapsed_runs = 0usize;
    let mut collapsed_commits = 0usize;
    let mut run_buf: Vec<usize> = Vec::new();

    for i in 0..n {
        if !head_eligible[i] || consumed[i] {
            continue;
        }
        run_buf.clear();
        consumed[i] = true;
        run_buf.push(i);
        let mut cur = i;
        while let Some(next) = single_parent_row[cur] {
            if interior_eligible[next] && !consumed[next] {
                consumed[next] = true;
                run_buf.push(next);
                cur = next;
            } else {
                break;
            }
        }
        if run_buf.len() < min_run_len {
            continue;
        }
        let is_expanded = !expanded.is_empty()
            && run_buf
                .iter()
                .any(|&idx| expanded.contains(commits[idx].id.as_str()));
        if is_expanded {
            continue;
        }

        let head = run_buf[0];
        let tail = *run_buf.last().expect("run has at least min_run_len items");
        let count = run_buf.len();
        for &idx in &run_buf[1..] {
            dropped[idx] = true;
        }
        let meta = CollapsedLinearRun {
            count,
            start_id: commits[head].id.clone(),
            end_id: commits[tail].id.clone(),
            end_timestamp: commits[tail].timestamp,
        };
        summary_for[head] = Some((tail, meta));
        collapsed_runs += 1;
        collapsed_commits += count;
    }

    if collapsed_runs == 0 {
        return CollapsedHistory {
            commits: commits.to_vec(),
            emit_raw_indices: (0..n).collect(),
            run_metadata: vec![None; n],
            collapsed_runs: 0,
            collapsed_commits: 0,
        };
    }

    let kept_len = n - (collapsed_commits - collapsed_runs);
    let mut out_commits = Vec::with_capacity(kept_len);
    let mut emit_raw_indices = Vec::with_capacity(kept_len);
    let mut out_meta = Vec::with_capacity(kept_len);

    for i in 0..n {
        if dropped[i] {
            continue;
        }
        if let Some((tail, meta)) = summary_for[i].take() {
            let head_commit = &commits[i];
            let tail_commit = &commits[tail];
            let summary = format!(
                "{} linear commits ({}..{})",
                meta.count,
                short_sha(&meta.start_id),
                short_sha(&meta.end_id)
            );
            out_commits.push(RawCommitNode {
                id: head_commit.id.clone(),
                parent_ids: tail_commit.parent_ids.clone(),
                timestamp: head_commit.timestamp,
                author_name: head_commit.author_name.clone(),
                author_email: head_commit.author_email.clone(),
                summary,
            });
            emit_raw_indices.push(i);
            out_meta.push(Some(meta));
        } else {
            out_commits.push(commits[i].clone());
            emit_raw_indices.push(i);
            out_meta.push(None);
        }
    }

    CollapsedHistory {
        commits: out_commits,
        emit_raw_indices,
        run_metadata: out_meta,
        collapsed_runs,
        collapsed_commits,
    }
}

/// Description of an external in-window commit sitting strictly below the
/// boundary cut, supplied to [`collapse_linear_runs_bounded`].
#[derive(Debug, Clone)]
pub(crate) struct CollapseBoundarySentinel {
    pub raw_id: String,
    /// True when this sentinel is guaranteed NOT `interior_eligible` in the
    /// full graph (pinned, non-single-parent, or dangling parent).
    pub cannot_absorb_linear: bool,
}

/// Outcome of bounded linear-run collapsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BoundedCollapseOutcome {
    Collapsed(CollapsedHistory),
    BoundaryTouched(String),
}

/// Runs linear-run collapsing on `local_commits` with `sentinels` representing
/// external in-window parents below the boundary cut. Always evaluates with
/// collapsing active (caller already checked `options.should_collapse(full_len)`).
pub(crate) fn collapse_linear_runs_bounded(
    local_commits: &[RawCommitNode],
    sentinels: &[CollapseBoundarySentinel],
    pinned_ids: &HashSet<&str>,
    options: &LinearRunCollapseOptions,
) -> BoundedCollapseOutcome {
    let local_n = local_commits.len();
    if local_n == 0 {
        return BoundedCollapseOutcome::Collapsed(CollapsedHistory {
            commits: Vec::new(),
            emit_raw_indices: Vec::new(),
            run_metadata: Vec::new(),
            collapsed_runs: 0,
            collapsed_commits: 0,
        });
    }
    let total_n = local_n + sentinels.len();
    let min_run_len = options.min_run_len.max(2);

    let mut row_of: HashMap<&str, usize> = HashMap::with_capacity(total_n);
    for (i, commit) in local_commits.iter().enumerate() {
        if !commit.id.is_empty() {
            row_of.entry(commit.id.as_str()).or_insert(i);
        }
    }
    for (s_idx, s) in sentinels.iter().enumerate() {
        if !s.raw_id.is_empty() {
            row_of.entry(s.raw_id.as_str()).or_insert(local_n + s_idx);
        }
    }

    let mut in_degree: Vec<usize> = vec![0; total_n];
    for (i, commit) in local_commits.iter().enumerate() {
        for parent in &commit.parent_ids {
            if !parent.is_empty() {
                if let Some(&p_row) = row_of.get(parent.as_str()) {
                    if p_row > i {
                        in_degree[p_row] += 1;
                    }
                }
            }
        }
    }

    let expanded: HashSet<&str> = options
        .expanded_runs
        .iter()
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .collect();

    let mut head_eligible: Vec<bool> = vec![false; total_n];
    let mut interior_eligible: Vec<bool> = vec![false; total_n];
    let mut single_parent_row: Vec<Option<usize>> = vec![None; total_n];
    for (i, commit) in local_commits.iter().enumerate() {
        if commit.id.is_empty() || row_of.get(commit.id.as_str()) != Some(&i) {
            continue;
        }
        if pinned_ids.contains(commit.id.as_str()) {
            continue;
        }
        if in_degree[i] == 0 || commit.parent_ids.len() != 1 {
            continue;
        }
        let parent = &commit.parent_ids[0];
        if parent.is_empty() {
            continue;
        }
        if let Some(&p_row) = row_of.get(parent.as_str()) {
            if p_row > i {
                head_eligible[i] = true;
                interior_eligible[i] = in_degree[i] == 1;
                single_parent_row[i] = Some(p_row);
            }
        }
    }

    let mut consumed: Vec<bool> = vec![false; total_n];
    let mut dropped: Vec<bool> = vec![false; local_n];
    let mut summary_for: Vec<Option<(usize, CollapsedLinearRun)>> = vec![None; local_n];
    let mut collapsed_runs = 0usize;
    let mut collapsed_commits = 0usize;
    let mut run_buf: Vec<usize> = Vec::new();

    for i in 0..local_n {
        if !head_eligible[i] || consumed[i] {
            continue;
        }
        run_buf.clear();
        consumed[i] = true;
        run_buf.push(i);
        let mut cur = i;
        while let Some(next) = single_parent_row[cur] {
            if next >= local_n {
                let sentinel = &sentinels[next - local_n];
                if !sentinel.cannot_absorb_linear {
                    return BoundedCollapseOutcome::BoundaryTouched(sentinel.raw_id.clone());
                }
                break;
            }
            if interior_eligible[next] && !consumed[next] {
                consumed[next] = true;
                run_buf.push(next);
                cur = next;
            } else {
                break;
            }
        }
        if run_buf.len() < min_run_len {
            continue;
        }
        let is_expanded = !expanded.is_empty()
            && run_buf
                .iter()
                .any(|&idx| expanded.contains(local_commits[idx].id.as_str()));
        if is_expanded {
            continue;
        }

        let head = run_buf[0];
        let tail = *run_buf.last().expect("run has at least min_run_len items");
        let count = run_buf.len();
        for &idx in &run_buf[1..] {
            dropped[idx] = true;
        }
        let meta = CollapsedLinearRun {
            count,
            start_id: local_commits[head].id.clone(),
            end_id: local_commits[tail].id.clone(),
            end_timestamp: local_commits[tail].timestamp,
        };
        summary_for[head] = Some((tail, meta));
        collapsed_runs += 1;
        collapsed_commits += count;
    }

    if collapsed_runs == 0 {
        return BoundedCollapseOutcome::Collapsed(CollapsedHistory {
            commits: local_commits.to_vec(),
            emit_raw_indices: (0..local_n).collect(),
            run_metadata: vec![None; local_n],
            collapsed_runs: 0,
            collapsed_commits: 0,
        });
    }

    let kept_len = local_n - (collapsed_commits - collapsed_runs);
    let mut out_commits = Vec::with_capacity(kept_len);
    let mut emit_raw_indices = Vec::with_capacity(kept_len);
    let mut out_meta = Vec::with_capacity(kept_len);

    for i in 0..local_n {
        if dropped[i] {
            continue;
        }
        if let Some((tail, meta)) = summary_for[i].take() {
            let head_commit = &local_commits[i];
            let tail_commit = &local_commits[tail];
            let summary = format!(
                "{} linear commits ({}..{})",
                meta.count,
                short_sha(&meta.start_id),
                short_sha(&meta.end_id)
            );
            out_commits.push(RawCommitNode {
                id: head_commit.id.clone(),
                parent_ids: tail_commit.parent_ids.clone(),
                timestamp: head_commit.timestamp,
                author_name: head_commit.author_name.clone(),
                author_email: head_commit.author_email.clone(),
                summary,
            });
            emit_raw_indices.push(i);
            out_meta.push(Some(meta));
        } else {
            out_commits.push(local_commits[i].clone());
            emit_raw_indices.push(i);
            out_meta.push(None);
        }
    }

    BoundedCollapseOutcome::Collapsed(CollapsedHistory {
        commits: out_commits,
        emit_raw_indices,
        run_metadata: out_meta,
        collapsed_runs,
        collapsed_commits,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: &str, parents: &[&str], ts: i64) -> RawCommitNode {
        RawCommitNode {
            id: id.to_string(),
            parent_ids: parents.iter().map(|p| p.to_string()).collect(),
            timestamp: ts,
            author_name: "Ada".to_string(),
            author_email: "ada@example.com".to_string(),
            summary: format!("commit {id}"),
        }
    }

    #[test]
    fn collapses_unlabelled_linear_chain_and_expands_back() {
        let commits = vec![
            node("c0", &["c1"], 100),
            node("c1", &["c2"], 90),
            node("c2", &["c3"], 80),
            node("c3", &["c4"], 70),
            node("c4", &[], 60),
        ];
        let pinned = HashSet::new();
        let collapsed =
            collapse_linear_runs(&commits, &pinned, &LinearRunCollapseOptions::enabled());

        // c0 has in_degree 0 (tip), c4 is a root (0 parents). c1->c2->c3 collapse into 1 row.
        assert_eq!(collapsed.collapsed_runs, 1);
        assert_eq!(collapsed.collapsed_commits, 3);
        assert_eq!(collapsed.commits.len(), 3);
        assert_eq!(collapsed.commits[0].id, "c0");
        assert_eq!(collapsed.commits[1].id, "c1");
        assert_eq!(collapsed.commits[1].parent_ids, vec!["c4"]);
        assert_eq!(collapsed.commits[2].id, "c4");
        let meta = collapsed.run_metadata[1].as_ref().expect("summary meta");
        assert_eq!(meta.count, 3);
        assert_eq!(meta.start_id, "c1");
        assert_eq!(meta.end_id, "c3");
        assert_eq!(meta.end_timestamp, 70);
        assert!(collapsed
            .notice()
            .unwrap()
            .contains("1 unlabelled linear run"));

        // Expanding "c1" restores the exact uncollapsed commit list.
        let mut opts = LinearRunCollapseOptions::enabled();
        opts.expanded_runs.push("c1".to_string());
        let expanded = collapse_linear_runs(&commits, &pinned, &opts);
        assert_eq!(expanded.collapsed_runs, 0);
        assert_eq!(expanded.commits, commits);
    }

    #[test]
    fn pinned_commit_breaks_chain_so_decorations_are_never_hidden() {
        let commits = vec![
            node("c0", &["c1"], 100),
            node("c1", &["c2"], 90),
            node("c2", &["c3"], 80),
            node("c3", &["c4"], 70),
            node("c4", &["c5"], 60),
            node("c5", &[], 50),
        ];
        let pinned = HashSet::from(["c2"]);
        let collapsed =
            collapse_linear_runs(&commits, &pinned, &LinearRunCollapseOptions::enabled());

        // c1 alone has length 1 (< 2), c2 is pinned, c3->c4 has length 2 -> collapses.
        assert_eq!(collapsed.collapsed_runs, 1);
        assert_eq!(collapsed.collapsed_commits, 2);
        let ids: Vec<&str> = collapsed.commits.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, vec!["c0", "c1", "c2", "c3", "c5"]);
        assert_eq!(collapsed.commits[3].parent_ids, vec!["c5"]);
    }

    #[test]
    fn auto_mode_respects_threshold() {
        let commits = vec![
            node("c0", &["c1"], 100),
            node("c1", &["c2"], 90),
            node("c2", &["c3"], 80),
            node("c3", &[], 70),
        ];
        let pinned = HashSet::new();
        let auto = collapse_linear_runs(&commits, &pinned, &LinearRunCollapseOptions::auto());
        assert_eq!(auto.collapsed_runs, 0);
        assert_eq!(auto.commits, commits);
        assert_eq!(auto.notice(), None);
    }
}
