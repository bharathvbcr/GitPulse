// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Structural supernode coarsening for deep commit histories.
//!
//! Loading 100k commits materializes every row in JSON and across the IPC
//! bridge, even when long stretches of history are unlabelled linear runs or
//! self-contained merged side branches. This pass runs in Rust before
//! [`LaneSolver::solve_with_mainline`] to collapse those two patterns into
//! deterministic, expandable supernode rows while preserving exact ancestry
//! connectivity and every [`LaneSolver`] invariant.
//!
//! # Structural patterns collapsed
//!
//! 1. **Merged side-branch spans** ([`SupernodeKind::MergedSideBranch`]):
//!    an unlabelled subgraph reachable from a non-first parent of a merge
//!    commit `m` whose internal commits have no ref decorations, are not HEAD
//!    or on the pinned mainline, and attach only to `m` and a single fork
//!    ancestor `F`. When `m` itself is unlabelled and has exactly two parents
//!    `[F, tip]`, `{m} ∪ S` collapses into one supernode wired to `[F]`;
//!    otherwise `m` stays visible and `S` (when `|S| >= 2`) collapses into a
//!    side-branch supernode on `m`'s second parent lane wired to `[F]`.
//! 2. **Unlabelled linear runs** ([`SupernodeKind::LinearRun`]):
//!    maximal consecutive runs of at least `min_linear_run` (default 3)
//!    single-parent, single-child commits that carry no ref decorations, are
//!    not HEAD, and are not the pinned mainline anchor.
//!
//! Both patterns are evaluated against the original graph's topology so that
//! span IDs are 100% deterministic and invariant to which other spans are
//! expanded. Expanding all supernodes reproduces the exact uncoarsened graph.

use super::{mainline_chain_ids, MainlineHint, RawCommitNode, RefDecoration};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};

/// Default raw-commit count above which [`CoarsenMode::Auto`] activates.
pub const DEFAULT_COARSEN_THRESHOLD: usize = 5_000;

/// Default minimum length of an unlabelled linear commit run before it
/// collapses into a [`SupernodeKind::LinearRun`] supernode.
pub const DEFAULT_MIN_LINEAR_RUN: usize = 3;

/// Upper bound on nodes explored per merge when searching for a single-entry
/// single-exit merged side-branch span, keeping worst-case runtime linear even
/// on pathological DAGs.
pub const MAX_SIDE_BRANCH_SCAN: usize = 2_048;

/// Which structural pattern was collapsed into a supernode row.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum SupernodeKind {
    /// A consecutive run of single-parent, single-child unlabelled commits.
    LinearRun,
    /// An unlabelled merged side-branch span attaching to one merge commit and
    /// one fork ancestor.
    MergedSideBranch,
}

/// Deterministic metadata attached to a coarsened supernode row in
/// [`super::VisualCommitRow`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct SupernodeMetadata {
    /// Stable deterministic identifier for this collapsed span, passed back in
    /// `expanded_span_ids` to materialize the span on demand.
    pub span_id: String,
    /// Number of original commits represented by this supernode row.
    pub commit_count: usize,
    /// Commit ID of the newest (entry/head) commit in the collapsed span.
    pub head_commit_id: String,
    /// Commit ID of the oldest (exit/tail) commit in the collapsed span.
    pub tail_commit_id: String,
    /// Structural pattern that produced this supernode.
    pub kind: SupernodeKind,
}

/// Controls whether graph coarsening runs for a commit graph request.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum CoarsenMode {
    /// Activate automatically when the raw commit count exceeds the configured
    /// row threshold (default [`DEFAULT_COARSEN_THRESHOLD`]).
    #[default]
    Auto,
    /// Force coarsening on regardless of commit count.
    On,
    /// Disable coarsening and return every commit row at full fidelity.
    Off,
}

/// Parameters controlling [`coarsen_history`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoarsenOptions {
    pub mode: CoarsenMode,
    pub threshold: usize,
    pub min_linear_run: usize,
    pub expanded_span_ids: Vec<String>,
}

impl Default for CoarsenOptions {
    fn default() -> Self {
        Self {
            mode: CoarsenMode::Auto,
            threshold: DEFAULT_COARSEN_THRESHOLD,
            min_linear_run: DEFAULT_MIN_LINEAR_RUN,
            expanded_span_ids: Vec::new(),
        }
    }
}

impl CoarsenOptions {
    /// Returns true when coarsening should run for a window of `commit_count`
    /// commits.
    pub fn should_activate(&self, commit_count: usize) -> bool {
        match self.mode {
            CoarsenMode::Off => false,
            CoarsenMode::On => true,
            CoarsenMode::Auto => commit_count > self.threshold,
        }
    }
}

/// Result of running [`coarsen_history`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoarsenedHistory {
    /// Topological commit list ready for [`super::LaneSolver::solve_with_mainline`].
    pub commits: Vec<RawCommitNode>,
    /// Raw input index corresponding to each emitted row in `commits`.
    pub emit_raw_indices: Vec<usize>,
    /// Metadata keyed by supernode row `id` (`span_id`), attached to solved
    /// [`super::VisualCommitRow`] entries after lane solving.
    pub supernodes: HashMap<String, SupernodeMetadata>,
    /// Number of supernode rows created.
    pub collapsed_spans: usize,
    /// Total number of original commits collapsed into supernodes.
    pub collapsed_commits: usize,
    /// Net rows removed (`collapsed_commits - collapsed_spans`).
    pub rows_saved: usize,
    /// Whether coarsening was active for this pass.
    pub active: bool,
}

impl CoarsenedHistory {
    /// Formats the completeness disclosure for [`crate::commands::CommitGraphPayload::notices`],
    /// or `None` when no spans were collapsed.
    pub fn format_notice(collapsed_spans: usize, collapsed_commits: usize) -> Option<String> {
        let rows_saved = collapsed_commits.saturating_sub(collapsed_spans);
        (collapsed_spans > 0).then(|| {
            format!(
                "Coarsened {} commits into {} expandable span{} ({} row{} hidden). \
                 Click a span pill to expand it, or switch to Full view to show every commit.",
                collapsed_commits,
                collapsed_spans,
                if collapsed_spans == 1 { "" } else { "s" },
                rows_saved,
                if rows_saved == 1 { "" } else { "s" },
            )
        })
    }

    /// Completeness disclosure for [`crate::commands::CommitGraphPayload::notices`],
    /// or `None` when no spans were collapsed.
    pub fn notice(&self) -> Option<String> {
        Self::format_notice(self.collapsed_spans, self.collapsed_commits)
    }
}

/// Deterministic 64-bit FNV-1a hash used for stable cross-platform span IDs.
fn fnv1a_64(parts: &[&[u8]]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for &byte in *part {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        // Field separator so ("ab", "c") != ("a", "bc").
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn make_span_id(
    kind: SupernodeKind,
    head_id: &str,
    tail_id: &str,
    commit_count: usize,
    existing_ids: &HashMap<&str, usize>,
) -> String {
    let tag = match kind {
        SupernodeKind::LinearRun => "lin",
        SupernodeKind::MergedSideBranch => "br",
    };
    let count_str = commit_count.to_string();
    let hash = fnv1a_64(&[
        tag.as_bytes(),
        head_id.as_bytes(),
        tail_id.as_bytes(),
        count_str.as_bytes(),
    ]);
    let mut candidate = format!("span:{tag}:{hash:016x}");
    let mut salt = 0u32;
    while existing_ids.contains_key(candidate.as_str()) {
        salt = salt.wrapping_add(1);
        candidate = format!("span:{tag}:{hash:016x}:{salt}");
    }
    candidate
}

/// Description of one collapsed span before materializing the output list.
struct SpanPlan {
    /// Row index in `commits` where the supernode row is emitted.
    emit_row: usize,
    /// Original commit ID whose incoming parent pointers from outside the span
    /// should be rewritten to `metadata.span_id`.
    entry_commit_id: String,
    /// Real exit ancestor commit ID wired as the supernode's `parent_ids[0]`.
    exit_parent_id: String,
    metadata: SupernodeMetadata,
}

/// Collapses unlabelled linear runs and merged side-branch spans into
/// deterministic supernodes.
///
/// Never collapses HEAD, any commit carrying a [`RefDecoration`], or the
/// pinned mainline anchor commit. Preserves exact topological order and parent
/// ancestry so [`super::LaneSolver::solve_with_mainline`] upholds all lane
/// placement invariants on the returned commits.
pub fn coarsen_history(
    commits: &[RawCommitNode],
    refs: &[RefDecoration],
    head_id: Option<&str>,
    mainline_hint: &MainlineHint,
    options: &CoarsenOptions,
) -> CoarsenedHistory {
    let n = commits.len();
    if n == 0 || !options.should_activate(n) {
        return CoarsenedHistory {
            commits: commits.to_vec(),
            emit_raw_indices: (0..n).collect(),
            supernodes: HashMap::new(),
            collapsed_spans: 0,
            collapsed_commits: 0,
            rows_saved: 0,
            active: false,
        };
    }

    // 1. Index first occurrence per commit ID (matching LaneSolver & simplify.rs).
    let mut row_of: HashMap<&str, usize> = HashMap::with_capacity(n);
    let mut is_duplicate_id = vec![false; n];
    for (i, c) in commits.iter().enumerate() {
        if c.id.is_empty() {
            is_duplicate_id[i] = true;
            continue;
        }
        if let Some(&first) = row_of.get(c.id.as_str()) {
            is_duplicate_id[i] = true;
            is_duplicate_id[first] = true;
        } else {
            row_of.insert(c.id.as_str(), i);
        }
    }

    // 2. Build in-window adjacency lists on the ORIGINAL graph.
    let mut parents_in_window: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut children_of: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut has_external_or_bad_parent = vec![false; n];

    for (i, c) in commits.iter().enumerate() {
        if is_duplicate_id[i] {
            has_external_or_bad_parent[i] = true;
        }
        let mut seen_parents: Vec<usize> = Vec::with_capacity(c.parent_ids.len());
        for p in &c.parent_ids {
            if p.is_empty() {
                has_external_or_bad_parent[i] = true;
                continue;
            }
            match row_of.get(p.as_str()) {
                Some(&r) if r > i => {
                    if seen_parents.contains(&r) {
                        has_external_or_bad_parent[i] = true;
                    } else {
                        seen_parents.push(r);
                        parents_in_window[i].push(r);
                        children_of[r].push(i);
                    }
                }
                _ => {
                    has_external_or_bad_parent[i] = true;
                }
            }
        }
    }

    // 3. Identify protected commits and the pinned mainline chain.
    let mut protected = vec![false; n];
    for (i, &dup) in is_duplicate_id.iter().enumerate() {
        if dup {
            protected[i] = true;
        }
    }
    if let Some(h) = head_id {
        if let Some(&idx) = row_of.get(h) {
            protected[idx] = true;
        }
    }
    for r in refs {
        if let Some(&idx) = row_of.get(r.commit_id.as_str()) {
            protected[idx] = true;
        }
    }

    let mainline_ids = mainline_chain_ids(commits, mainline_hint);
    let mut mainline_set: HashSet<usize> = HashSet::with_capacity(mainline_ids.len());
    for (pos, id) in mainline_ids.iter().enumerate() {
        if let Some(&idx) = row_of.get(id.as_str()) {
            mainline_set.insert(idx);
            // Never collapse the pinned mainline anchor commit.
            if pos == 0 {
                protected[idx] = true;
            }
        }
    }

    let expanded_set: HashSet<&str> = options
        .expanded_span_ids
        .iter()
        .map(String::as_str)
        .collect();

    // `claimed[i]` = commit i is part of a collapsed supernode.
    let mut claimed = vec![false; n];
    // `expanded_locked[i]` = commit i belongs to a span explicitly expanded by
    // the user, so a subsequent pattern must not re-collapse it.
    let mut expanded_locked = vec![false; n];
    let mut plans: Vec<SpanPlan> = Vec::new();

    // 4. Pattern 1: Merged side-branch spans.
    // Iterate newest-first so an outer unlabelled merged branch claims nested
    // internal merges before the inner merge is visited.
    for m in 0..n {
        if claimed[m] || expanded_locked[m] {
            continue;
        }
        if commits[m].parent_ids.len() < 2 || parents_in_window[m].len() < 2 {
            continue;
        }
        // Only inspect non-first parents of `m`.
        let first_parent = parents_in_window[m][0];
        let merge_parents_snapshot = parents_in_window[m].clone();
        for &tip in &merge_parents_snapshot[1..] {
            if claimed[m] || expanded_locked[m] {
                break;
            }
            if tip == first_parent
                || protected[tip]
                || mainline_set.contains(&tip)
                || claimed[tip]
                || expanded_locked[tip]
                || has_external_or_bad_parent[tip]
                || parents_in_window[tip].is_empty()
                || children_of[tip].len() != 1
                || children_of[tip][0] != m
            {
                continue;
            }

            // Single-entry single-exit (SESE) topological walk from `tip`.
            let Some((members, fork_ancestor)) = find_side_branch_span(
                tip,
                &parents_in_window,
                &children_of,
                &protected,
                &mainline_set,
                &claimed,
                &expanded_locked,
                &has_external_or_bad_parent,
            ) else {
                continue;
            };

            // Determine whether `m` itself is folded into this span (2-parent
            // unlabelled merge whose first parent IS the fork ancestor `F`) or
            // stays visible as a merge node with `S` collapsed on the side lane.
            let fold_merge = !protected[m]
                && !has_external_or_bad_parent[m]
                && commits[m].parent_ids.len() == 2
                && first_parent == fork_ancestor;

            let total_commits = if fold_merge {
                1 + members.len()
            } else {
                members.len()
            };

            // Collapsing must strictly reduce row count (at least 2 commits).
            if total_commits < 2 {
                continue;
            }

            let emit_row = if fold_merge { m } else { tip };
            let tail_row = *members.iter().max().expect("non-empty side branch");
            let head_commit_id = commits[emit_row].id.clone();
            let tail_commit_id = commits[tail_row].id.clone();
            let span_id = make_span_id(
                SupernodeKind::MergedSideBranch,
                &head_commit_id,
                &tail_commit_id,
                total_commits,
                &row_of,
            );

            if expanded_set.contains(span_id.as_str()) {
                if fold_merge {
                    expanded_locked[m] = true;
                }
                for &u in &members {
                    expanded_locked[u] = true;
                }
                continue;
            }

            if fold_merge {
                claimed[m] = true;
            }
            for &u in &members {
                claimed[u] = true;
            }

            plans.push(SpanPlan {
                emit_row,
                entry_commit_id: head_commit_id.clone(),
                exit_parent_id: commits[fork_ancestor].id.clone(),
                metadata: SupernodeMetadata {
                    span_id,
                    commit_count: total_commits,
                    head_commit_id,
                    tail_commit_id,
                    kind: SupernodeKind::MergedSideBranch,
                },
            });
        }
    }

    // 5. Pattern 2: Unlabelled linear runs of at least `min_linear_run`
    // consecutive single-parent, single-child commits (evaluated on the original
    // graph's adjacency so span IDs are independent of Pattern 1 expansion).
    let min_run = options.min_linear_run.max(2);
    let linear_eligible: Vec<bool> = (0..n)
        .map(|u| {
            !protected[u]
                && !claimed[u]
                && !expanded_locked[u]
                && !has_external_or_bad_parent[u]
                && commits[u].parent_ids.len() == 1
                && parents_in_window[u].len() == 1
                && children_of[u].len() == 1
        })
        .collect();

    let mut visited_linear = vec![false; n];
    for i in 0..n {
        if visited_linear[i] || !linear_eligible[i] {
            continue;
        }
        // Only start at the head of a maximal run (whose single child is NOT
        // itself eligible to continue the same run).
        let child = children_of[i][0];
        if linear_eligible[child] && parents_in_window[child][0] == i {
            continue;
        }

        let mut run = vec![i];
        visited_linear[i] = true;
        let mut curr = i;
        loop {
            let next = parents_in_window[curr][0];
            if !visited_linear[next] && linear_eligible[next] && children_of[next][0] == curr {
                run.push(next);
                visited_linear[next] = true;
                curr = next;
            } else {
                break;
            }
        }

        if run.len() < min_run {
            continue;
        }

        let head = run[0];
        let tail = *run.last().expect("non-empty run");
        let exit_parent = parents_in_window[tail][0];
        let head_commit_id = commits[head].id.clone();
        let tail_commit_id = commits[tail].id.clone();
        let span_id = make_span_id(
            SupernodeKind::LinearRun,
            &head_commit_id,
            &tail_commit_id,
            run.len(),
            &row_of,
        );

        if expanded_set.contains(span_id.as_str()) {
            for &u in &run {
                expanded_locked[u] = true;
            }
            continue;
        }

        for &u in &run {
            claimed[u] = true;
        }

        plans.push(SpanPlan {
            emit_row: head,
            entry_commit_id: head_commit_id.clone(),
            exit_parent_id: commits[exit_parent].id.clone(),
            metadata: SupernodeMetadata {
                span_id,
                commit_count: run.len(),
                head_commit_id,
                tail_commit_id,
                kind: SupernodeKind::LinearRun,
            },
        });
    }

    if plans.is_empty() {
        return CoarsenedHistory {
            commits: commits.to_vec(),
            emit_raw_indices: (0..n).collect(),
            supernodes: HashMap::new(),
            collapsed_spans: 0,
            collapsed_commits: 0,
            rows_saved: 0,
            active: true,
        };
    }

    // 6. Materialize coarsened commit list in original topological order.
    let mut emit_at: HashMap<usize, usize> = HashMap::with_capacity(plans.len());
    let mut parent_rewrite: HashMap<&str, &str> = HashMap::with_capacity(plans.len());
    for (idx, plan) in plans.iter().enumerate() {
        emit_at.insert(plan.emit_row, idx);
        parent_rewrite.insert(
            plan.entry_commit_id.as_str(),
            plan.metadata.span_id.as_str(),
        );
    }

    let collapsed_spans = plans.len();
    let collapsed_commits: usize = plans.iter().map(|p| p.metadata.commit_count).sum();
    let rows_saved = collapsed_commits.saturating_sub(collapsed_spans);

    let mut out_commits = Vec::with_capacity(n - rows_saved);
    let mut emit_raw_indices = Vec::with_capacity(n - rows_saved);
    for (i, commit) in commits.iter().enumerate() {
        if let Some(&plan_idx) = emit_at.get(&i) {
            let plan = &plans[plan_idx];
            // Rewrite the exit parent too if it happens to be the entry of
            // another span (defensive; structurally Pattern 1 & 2 exits are
            // surviving commits, so this is normally a no-op).
            let exit_parent = parent_rewrite
                .get(plan.exit_parent_id.as_str())
                .map(|s| (*s).to_string())
                .unwrap_or_else(|| plan.exit_parent_id.clone());
            let summary = match plan.metadata.kind {
                SupernodeKind::LinearRun => {
                    format!("{} commits", plan.metadata.commit_count)
                }
                SupernodeKind::MergedSideBranch => {
                    format!("{} merged commits", plan.metadata.commit_count)
                }
            };
            out_commits.push(RawCommitNode {
                id: plan.metadata.span_id.clone(),
                parent_ids: vec![exit_parent],
                timestamp: commit.timestamp,
                author_name: String::new(),
                author_email: String::new(),
                summary,
            });
            emit_raw_indices.push(i);
        } else if !claimed[i] {
            let mut rewritten = commit.clone();
            for p in &mut rewritten.parent_ids {
                if let Some(&target) = parent_rewrite.get(p.as_str()) {
                    *p = target.to_string();
                }
            }
            out_commits.push(rewritten);
            emit_raw_indices.push(i);
        }
    }

    let mut supernodes = HashMap::with_capacity(plans.len());
    for plan in plans {
        supernodes.insert(plan.metadata.span_id.clone(), plan.metadata);
    }

    CoarsenedHistory {
        commits: out_commits,
        emit_raw_indices,
        supernodes,
        collapsed_spans,
        collapsed_commits,
        rows_saved,
        active: true,
    }
}

/// Description of an external in-window commit sitting strictly below the
/// boundary cut, supplied to [`coarsen_history_bounded`] so commits inside the
/// local boundary see exact parent visibility and rewrite targets.
#[derive(Debug, Clone)]
pub(crate) struct CoarsenBoundarySentinel {
    /// Raw commit ID (for supernodes, `head_commit_id`).
    pub raw_id: String,
    /// Condensed row ID to rewrite outgoing parent pointers to when this
    /// sentinel is the entry commit of a surviving supernode below the cut.
    pub rewrite_to_id: Option<String>,
    /// True when this sentinel is guaranteed unabsorbable by Pattern 1
    /// (`MergedSideBranch`) in the full graph (protected, mainline, or dangling).
    pub cannot_absorb_branch: bool,
    /// True when this sentinel is guaranteed unabsorbable by Pattern 2
    /// (`LinearRun`) in the full graph (protected, non-single-parent,
    /// `MergedSideBranch`, or dangling).
    pub cannot_absorb_linear: bool,
}

/// Outcome of bounded boundary coarsening.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BoundedCoarsenOutcome {
    /// Boundary was provably safe; condensed prefix matches full `coarsen_history`.
    Condensed(CoarsenedHistory),
    /// A Pattern 1 or Pattern 2 span tried to absorb a sentinel that is not
    /// guaranteed unabsorbable; caller must advance the cut past this commit ID.
    BoundaryTouched(String),
}

enum SideBranchScan {
    Found(Vec<usize>, usize),
    None,
    BoundaryTouched(String),
}

/// Runs supernode coarsening on `local_commits` with `sentinels` representing
/// external in-window parents below the boundary cut. Always evaluates with
/// coarsening active (caller already checked `options.should_activate(full_len)`).
pub(crate) fn coarsen_history_bounded(
    local_commits: &[RawCommitNode],
    sentinels: &[CoarsenBoundarySentinel],
    refs: &[RefDecoration],
    head_id: Option<&str>,
    mainline_hint: &MainlineHint,
    options: &CoarsenOptions,
) -> BoundedCoarsenOutcome {
    let local_n = local_commits.len();
    if local_n == 0 {
        return BoundedCoarsenOutcome::Condensed(CoarsenedHistory {
            commits: Vec::new(),
            emit_raw_indices: Vec::new(),
            supernodes: HashMap::new(),
            collapsed_spans: 0,
            collapsed_commits: 0,
            rows_saved: 0,
            active: true,
        });
    }
    let total_n = local_n + sentinels.len();

    // 1. Index first occurrence per commit ID across `local_commits ++ sentinels`.
    let mut row_of: HashMap<&str, usize> = HashMap::with_capacity(total_n);
    let mut is_duplicate_id = vec![false; total_n];
    for (i, c) in local_commits.iter().enumerate() {
        if c.id.is_empty() {
            is_duplicate_id[i] = true;
            continue;
        }
        if let Some(&first) = row_of.get(c.id.as_str()) {
            is_duplicate_id[i] = true;
            is_duplicate_id[first] = true;
        } else {
            row_of.insert(c.id.as_str(), i);
        }
    }
    for (s_idx, s) in sentinels.iter().enumerate() {
        let idx = local_n + s_idx;
        if !s.raw_id.is_empty() {
            row_of.entry(s.raw_id.as_str()).or_insert(idx);
        }
    }

    let id_at = |idx: usize| -> &str {
        if idx < local_n {
            local_commits[idx].id.as_str()
        } else {
            sentinels[idx - local_n].raw_id.as_str()
        }
    };

    // 2. Build in-window adjacency lists.
    let mut parents_in_window: Vec<Vec<usize>> = vec![Vec::new(); total_n];
    let mut children_of: Vec<Vec<usize>> = vec![Vec::new(); total_n];
    let mut has_external_or_bad_parent = vec![false; total_n];

    for (i, c) in local_commits.iter().enumerate() {
        if is_duplicate_id[i] {
            has_external_or_bad_parent[i] = true;
        }
        let mut seen_parents: Vec<usize> = Vec::with_capacity(c.parent_ids.len());
        for p in &c.parent_ids {
            if p.is_empty() {
                has_external_or_bad_parent[i] = true;
                continue;
            }
            match row_of.get(p.as_str()) {
                Some(&r) if r > i => {
                    if seen_parents.contains(&r) {
                        has_external_or_bad_parent[i] = true;
                    } else {
                        seen_parents.push(r);
                        parents_in_window[i].push(r);
                        children_of[r].push(i);
                    }
                }
                _ => {
                    has_external_or_bad_parent[i] = true;
                }
            }
        }
    }
    for idx in local_n..total_n {
        has_external_or_bad_parent[idx] = true;
    }

    // 3. Identify protected commits and the pinned mainline chain.
    let mut protected = vec![false; total_n];
    for (i, &dup) in is_duplicate_id.iter().enumerate() {
        if dup {
            protected[i] = true;
        }
    }
    for idx in local_n..total_n {
        protected[idx] = true;
    }
    if let Some(h) = head_id {
        if let Some(&idx) = row_of.get(h) {
            protected[idx] = true;
        }
    }
    for r in refs {
        if let Some(&idx) = row_of.get(r.commit_id.as_str()) {
            protected[idx] = true;
        }
    }

    let mainline_ids = mainline_chain_ids(local_commits, mainline_hint);
    let mut mainline_set: HashSet<usize> = HashSet::with_capacity(mainline_ids.len());
    for (pos, id) in mainline_ids.iter().enumerate() {
        if let Some(&idx) = row_of.get(id.as_str()) {
            mainline_set.insert(idx);
            if pos == 0 {
                protected[idx] = true;
            }
        }
    }

    let expanded_set: HashSet<&str> = options
        .expanded_span_ids
        .iter()
        .map(String::as_str)
        .collect();

    let mut claimed = vec![false; total_n];
    let mut expanded_locked = vec![false; total_n];
    let mut plans: Vec<SpanPlan> = Vec::new();

    // 4. Pattern 1: Merged side-branch spans.
    for m in 0..local_n {
        if claimed[m] || expanded_locked[m] {
            continue;
        }
        if local_commits[m].parent_ids.len() < 2 || parents_in_window[m].len() < 2 {
            continue;
        }
        let first_parent = parents_in_window[m][0];
        let merge_parents_snapshot = parents_in_window[m].clone();
        for &tip in &merge_parents_snapshot[1..] {
            if claimed[m] || expanded_locked[m] {
                break;
            }
            if tip >= local_n {
                if !sentinels[tip - local_n].cannot_absorb_branch {
                    return BoundedCoarsenOutcome::BoundaryTouched(id_at(tip).to_string());
                }
                continue;
            }
            if tip == first_parent
                || protected[tip]
                || mainline_set.contains(&tip)
                || claimed[tip]
                || expanded_locked[tip]
                || has_external_or_bad_parent[tip]
                || parents_in_window[tip].is_empty()
                || children_of[tip].len() != 1
                || children_of[tip][0] != m
            {
                continue;
            }

            let (members, fork_ancestor) = match find_side_branch_span_bounded(
                tip,
                local_n,
                sentinels,
                &parents_in_window,
                &children_of,
                &protected,
                &mainline_set,
                &claimed,
                &expanded_locked,
                &has_external_or_bad_parent,
            ) {
                SideBranchScan::Found(members, fork) => (members, fork),
                SideBranchScan::None => continue,
                SideBranchScan::BoundaryTouched(id) => {
                    return BoundedCoarsenOutcome::BoundaryTouched(id);
                }
            };

            let fold_merge = !protected[m]
                && !has_external_or_bad_parent[m]
                && local_commits[m].parent_ids.len() == 2
                && first_parent == fork_ancestor;

            let total_commits = if fold_merge {
                1 + members.len()
            } else {
                members.len()
            };

            if total_commits < 2 {
                continue;
            }

            let emit_row = if fold_merge { m } else { tip };
            let tail_row = *members.iter().max().expect("non-empty side branch");
            let head_commit_id = local_commits[emit_row].id.clone();
            let tail_commit_id = local_commits[tail_row].id.clone();
            let span_id = make_span_id(
                SupernodeKind::MergedSideBranch,
                &head_commit_id,
                &tail_commit_id,
                total_commits,
                &row_of,
            );

            if expanded_set.contains(span_id.as_str()) {
                if fold_merge {
                    expanded_locked[m] = true;
                }
                for &u in &members {
                    expanded_locked[u] = true;
                }
                continue;
            }

            if fold_merge {
                claimed[m] = true;
            }
            for &u in &members {
                claimed[u] = true;
            }

            plans.push(SpanPlan {
                emit_row,
                entry_commit_id: head_commit_id.clone(),
                exit_parent_id: id_at(fork_ancestor).to_string(),
                metadata: SupernodeMetadata {
                    span_id,
                    commit_count: total_commits,
                    head_commit_id,
                    tail_commit_id,
                    kind: SupernodeKind::MergedSideBranch,
                },
            });
        }
    }

    // 5. Pattern 2: Unlabelled linear runs.
    let min_run = options.min_linear_run.max(2);
    let mut linear_eligible = vec![false; total_n];
    for u in 0..local_n {
        linear_eligible[u] = !protected[u]
            && !claimed[u]
            && !expanded_locked[u]
            && !has_external_or_bad_parent[u]
            && local_commits[u].parent_ids.len() == 1
            && parents_in_window[u].len() == 1
            && children_of[u].len() == 1;
    }

    let mut visited_linear = vec![false; total_n];
    for i in 0..local_n {
        if visited_linear[i] || !linear_eligible[i] {
            continue;
        }
        let child = children_of[i][0];
        if linear_eligible[child] && parents_in_window[child][0] == i {
            continue;
        }

        let mut run = vec![i];
        visited_linear[i] = true;
        let mut curr = i;
        loop {
            let next = parents_in_window[curr][0];
            if next >= local_n {
                if !sentinels[next - local_n].cannot_absorb_linear {
                    return BoundedCoarsenOutcome::BoundaryTouched(id_at(next).to_string());
                }
                break;
            }
            if !visited_linear[next] && linear_eligible[next] && children_of[next][0] == curr {
                run.push(next);
                visited_linear[next] = true;
                curr = next;
            } else {
                break;
            }
        }

        if run.len() < min_run {
            continue;
        }

        let head = run[0];
        let tail = *run.last().expect("non-empty run");
        let exit_parent = parents_in_window[tail][0];
        let head_commit_id = local_commits[head].id.clone();
        let tail_commit_id = local_commits[tail].id.clone();
        let span_id = make_span_id(
            SupernodeKind::LinearRun,
            &head_commit_id,
            &tail_commit_id,
            run.len(),
            &row_of,
        );

        if expanded_set.contains(span_id.as_str()) {
            for &u in &run {
                expanded_locked[u] = true;
            }
            continue;
        }

        for &u in &run {
            claimed[u] = true;
        }

        plans.push(SpanPlan {
            emit_row: head,
            entry_commit_id: head_commit_id.clone(),
            exit_parent_id: id_at(exit_parent).to_string(),
            metadata: SupernodeMetadata {
                span_id,
                commit_count: run.len(),
                head_commit_id,
                tail_commit_id,
                kind: SupernodeKind::LinearRun,
            },
        });
    }

    // 6. Materialize coarsened commit list (for `0..local_n` only), applying
    //    both internal span rewrites and external sentinel supernode rewrites.
    let mut emit_at: HashMap<usize, usize> = HashMap::with_capacity(plans.len());
    let mut parent_rewrite: HashMap<&str, &str> =
        HashMap::with_capacity(plans.len() + sentinels.len());
    for s in sentinels {
        if let Some(target) = s.rewrite_to_id.as_deref() {
            parent_rewrite.insert(s.raw_id.as_str(), target);
        }
    }
    for (idx, plan) in plans.iter().enumerate() {
        emit_at.insert(plan.emit_row, idx);
        parent_rewrite.insert(
            plan.entry_commit_id.as_str(),
            plan.metadata.span_id.as_str(),
        );
    }

    let collapsed_spans = plans.len();
    let collapsed_commits: usize = plans.iter().map(|p| p.metadata.commit_count).sum();
    let rows_saved = collapsed_commits.saturating_sub(collapsed_spans);

    let mut out_commits = Vec::with_capacity(local_n - rows_saved);
    let mut emit_raw_indices = Vec::with_capacity(local_n - rows_saved);
    for (i, commit) in local_commits.iter().enumerate() {
        if let Some(&plan_idx) = emit_at.get(&i) {
            let plan = &plans[plan_idx];
            let exit_parent = parent_rewrite
                .get(plan.exit_parent_id.as_str())
                .map(|s| (*s).to_string())
                .unwrap_or_else(|| plan.exit_parent_id.clone());
            let summary = match plan.metadata.kind {
                SupernodeKind::LinearRun => {
                    format!("{} commits", plan.metadata.commit_count)
                }
                SupernodeKind::MergedSideBranch => {
                    format!("{} merged commits", plan.metadata.commit_count)
                }
            };
            out_commits.push(RawCommitNode {
                id: plan.metadata.span_id.clone(),
                parent_ids: vec![exit_parent],
                timestamp: commit.timestamp,
                author_name: String::new(),
                author_email: String::new(),
                summary,
            });
            emit_raw_indices.push(i);
        } else if !claimed[i] {
            let mut rewritten = commit.clone();
            for p in &mut rewritten.parent_ids {
                if let Some(&target) = parent_rewrite.get(p.as_str()) {
                    *p = target.to_string();
                }
            }
            out_commits.push(rewritten);
            emit_raw_indices.push(i);
        }
    }

    let mut supernodes = HashMap::with_capacity(plans.len());
    for plan in plans {
        supernodes.insert(plan.metadata.span_id.clone(), plan.metadata);
    }

    BoundedCoarsenOutcome::Condensed(CoarsenedHistory {
        commits: out_commits,
        emit_raw_indices,
        supernodes,
        collapsed_spans,
        collapsed_commits,
        rows_saved,
        active: true,
    })
}

#[allow(clippy::too_many_arguments)]
fn find_side_branch_span_bounded(
    tip: usize,
    local_n: usize,
    sentinels: &[CoarsenBoundarySentinel],
    parents_in_window: &[Vec<usize>],
    children_of: &[Vec<usize>],
    protected: &[bool],
    mainline_set: &HashSet<usize>,
    claimed: &[bool],
    expanded_locked: &[bool],
    has_external_or_bad_parent: &[bool],
) -> SideBranchScan {
    let mut members_vec = vec![tip];
    let mut members_set = HashSet::new();
    members_set.insert(tip);

    let mut exits: BTreeSet<usize> = BTreeSet::new();
    for &p in &parents_in_window[tip] {
        exits.insert(p);
    }

    while !exits.is_empty() {
        let u = *exits.iter().next().expect("non-empty exits");
        exits.remove(&u);

        let all_children_inside =
            !children_of[u].is_empty() && children_of[u].iter().all(|c| members_set.contains(c));
        if u >= local_n {
            let sentinel = &sentinels[u - local_n];
            if !sentinel.cannot_absorb_branch && all_children_inside {
                return SideBranchScan::BoundaryTouched(sentinel.raw_id.clone());
            }
            if exits.is_empty() {
                return SideBranchScan::Found(members_vec, u);
            }
            return SideBranchScan::None;
        }

        let can_absorb = !protected[u]
            && !mainline_set.contains(&u)
            && !claimed[u]
            && !expanded_locked[u]
            && !has_external_or_bad_parent[u]
            && !parents_in_window[u].is_empty()
            && all_children_inside;

        if can_absorb {
            if members_vec.len() >= MAX_SIDE_BRANCH_SCAN {
                return SideBranchScan::None;
            }
            members_vec.push(u);
            members_set.insert(u);
            for &p in &parents_in_window[u] {
                exits.insert(p);
            }
        } else if exits.is_empty() {
            return SideBranchScan::Found(members_vec, u);
        } else {
            return SideBranchScan::None;
        }
    }

    SideBranchScan::None
}

/// Walks down from `tip` in topological order to find a closed single-entry
/// single-exit (SESE) side-branch subgraph `S` whose only exit is a single
/// fork ancestor `F`.
#[allow(clippy::too_many_arguments)]
fn find_side_branch_span(
    tip: usize,
    parents_in_window: &[Vec<usize>],
    children_of: &[Vec<usize>],
    protected: &[bool],
    mainline_set: &HashSet<usize>,
    claimed: &[bool],
    expanded_locked: &[bool],
    has_external_or_bad_parent: &[bool],
) -> Option<(Vec<usize>, usize)> {
    let mut members_vec = vec![tip];
    let mut members_set = HashSet::new();
    members_set.insert(tip);

    let mut exits: BTreeSet<usize> = BTreeSet::new();
    for &p in &parents_in_window[tip] {
        exits.insert(p);
    }

    while !exits.is_empty() {
        let u = *exits.iter().next().expect("non-empty exits");
        exits.remove(&u);

        let all_children_inside =
            !children_of[u].is_empty() && children_of[u].iter().all(|c| members_set.contains(c));
        let can_absorb = !protected[u]
            && !mainline_set.contains(&u)
            && !claimed[u]
            && !expanded_locked[u]
            && !has_external_or_bad_parent[u]
            && !parents_in_window[u].is_empty()
            && all_children_inside;

        if can_absorb {
            if members_vec.len() >= MAX_SIDE_BRANCH_SCAN {
                return None;
            }
            members_vec.push(u);
            members_set.insert(u);
            for &p in &parents_in_window[u] {
                exits.insert(p);
            }
        } else if exits.is_empty() {
            // `u` is the unique exit ancestor `F` of the entire subgraph `S`.
            return Some((members_vec, u));
        } else {
            // `u` cannot be absorbed, and another exit with row > u exists;
            // since parents sit strictly below children, the other exits can
            // never converge back to `u`, so `S` has multiple distinct exits.
            return None;
        }
    }

    // Reached a root without converging on a fork ancestor.
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::{LaneSolver, RefKind};

    fn node(id: &str, parents: &[&str]) -> RawCommitNode {
        RawCommitNode {
            id: id.to_string(),
            parent_ids: parents.iter().map(|p| p.to_string()).collect(),
            timestamp: 1_700_000_000,
            author_name: "Ada".to_string(),
            author_email: "ada@example.com".to_string(),
            summary: format!("commit {id}"),
        }
    }

    fn force_options() -> CoarsenOptions {
        CoarsenOptions {
            mode: CoarsenMode::On,
            threshold: 0,
            min_linear_run: 3,
            expanded_span_ids: Vec::new(),
        }
    }

    #[test]
    fn collapses_unlabelled_linear_run_and_preserves_head_and_refs() {
        // c0 (HEAD) -> c1 -> c2 -> c3 -> c4 (tagged) -> c5 -> c6 -> c7 -> c8 (root)
        let commits = vec![
            node("c0", &["c1"]),
            node("c1", &["c2"]),
            node("c2", &["c3"]),
            node("c3", &["c4"]),
            node("c4", &["c5"]),
            node("c5", &["c6"]),
            node("c6", &["c7"]),
            node("c7", &["c8"]),
            node("c8", &[]),
        ];
        let refs = vec![RefDecoration {
            name: "v1.0".to_string(),
            kind: RefKind::Tag,
            commit_id: "c4".to_string(),
            is_head: false,
            remote: None,
        }];
        let res = coarsen_history(
            &commits,
            &refs,
            Some("c0"),
            &MainlineHint::default(),
            &force_options(),
        );
        assert!(res.active);
        assert_eq!(res.collapsed_spans, 2);
        assert_eq!(res.collapsed_commits, 6);
        assert_eq!(res.rows_saved, 4);
        assert_eq!(res.commits.len(), 5);
        assert_eq!(res.commits[0].id, "c0");
        assert!(res.supernodes.contains_key(&res.commits[1].id));
        assert_eq!(res.commits[2].id, "c4");
        assert!(res.supernodes.contains_key(&res.commits[3].id));
        assert_eq!(res.commits[4].id, "c8");
        assert!(res.notice().is_some());
    }

    #[test]
    fn collapses_merged_side_branch_and_expands_back_cleanly() {
        // c0 (HEAD) -> m (merge of [f, s1]) ; s1 -> s2 -> s3 -> f ; f -> root
        let commits = vec![
            node("c0", &["m"]),
            node("m", &["f", "s1"]),
            node("s1", &["s2"]),
            node("s2", &["s3"]),
            node("s3", &["f"]),
            node("f", &["root"]),
            node("root", &[]),
        ];
        let res = coarsen_history(
            &commits,
            &[],
            Some("c0"),
            &MainlineHint::default(),
            &force_options(),
        );
        assert_eq!(res.collapsed_spans, 1);
        let span = res.supernodes.values().next().expect("one span");
        assert_eq!(span.kind, SupernodeKind::MergedSideBranch);
        assert_eq!(span.commit_count, 4);
        assert_eq!(span.head_commit_id, "m");
        assert_eq!(span.tail_commit_id, "s3");

        // Expanding that span restores the exact original commits.
        let mut opts = force_options();
        opts.expanded_span_ids.push(span.span_id.clone());
        let expanded = coarsen_history(&commits, &[], Some("c0"), &MainlineHint::default(), &opts);
        assert_eq!(expanded.collapsed_spans, 0);
        assert_eq!(expanded.commits, commits);

        let uncoarsened_rows = LaneSolver::new(12).solve(commits.clone());
        let expanded_rows = LaneSolver::new(12).solve(expanded.commits.clone());
        assert_eq!(expanded_rows, uncoarsened_rows);
    }

    #[test]
    fn protected_merge_keeps_merge_node_and_collapses_side_branch_on_side_lane() {
        // m (HEAD, merge of [f, s1]) ; s1 -> s2 -> s3 -> f ; f -> root
        let commits = vec![
            node("m", &["f", "s1"]),
            node("s1", &["s2"]),
            node("s2", &["s3"]),
            node("s3", &["f"]),
            node("f", &["root"]),
            node("root", &[]),
        ];
        let res = coarsen_history(
            &commits,
            &[],
            Some("m"),
            &MainlineHint::default(),
            &force_options(),
        );
        assert_eq!(res.collapsed_spans, 1);
        assert_eq!(res.commits[0].id, "m");
        assert_eq!(res.commits[0].parent_ids.len(), 2);
        let span = res.supernodes.get(&res.commits[1].id).expect("side span");
        assert_eq!(span.kind, SupernodeKind::MergedSideBranch);
        assert_eq!(span.commit_count, 3);
        assert_eq!(span.head_commit_id, "s1");
        assert_eq!(span.tail_commit_id, "s3");
        assert_eq!(res.commits[0].parent_ids[1], span.span_id);
        assert_eq!(res.commits[1].parent_ids, vec!["f"]);
    }

    #[test]
    fn auto_mode_respects_threshold() {
        let commits = vec![
            node("c0", &["c1"]),
            node("c1", &["c2"]),
            node("c2", &["c3"]),
            node("c3", &["c4"]),
            node("c4", &[]),
        ];
        // Default threshold is 5_000 -> inactive for 5 commits.
        let res = coarsen_history(
            &commits,
            &[],
            Some("c0"),
            &MainlineHint::default(),
            &CoarsenOptions::default(),
        );
        assert!(!res.active);
        assert_eq!(res.commits, commits);
        assert_eq!(res.notice(), None);
    }
}
