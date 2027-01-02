// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Bounded boundary re-condensation and incremental prefix splicing for
//! coarsened (`CoarsenMode::Auto`/`On`) and linear-collapsed
//! (`LinearRunCollapseOptions::auto()`/`enabled()`) [`SolvedGraphSession`]s.
//!
//! Instead of discarding `old-tips..new-tips` range reads and forcing a full
//! history walk + full condensation on every new commit in repositories over
//! 5,000 commits, this module:
//! 1. Locates a clean boundary cut row `cut_row` strictly below all `prefix`
//!    parent attachments, changed ref/HEAD/mainline pins, and affected spans.
//! 2. Re-runs `coarsen_history_bounded` or `collapse_linear_runs_bounded` ONLY
//!    on `prefix ++ head_raw_buffer[0..raw_cut]` with boundary sentinels.
//! 3. Handles `max_commits` tail truncation from `tail_raw_buffer`.
//! 4. Splices the newly condensed prefix into [`SolvedGraphSession`] via
//!    [`LaneSolver::solve_incremental_prefix_replacing_session`] and
//!    [`SolvedGraphSession::apply_incremental_prefix_condensed`], maintaining
//!    exact per-block raw digests and `assembly_notices`.
//! 5. Returns `Err(prior)` whenever any invariant cannot be proven within the
//!    bounded head/tail buffers so callers fall back cleanly to a full walk.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use crate::graph::coarsen::{
    coarsen_history_bounded, BoundedCoarsenOutcome, CoarsenBoundarySentinel,
};
use crate::graph::collapse::{
    collapse_linear_runs_bounded, BoundedCollapseOutcome, CollapseBoundarySentinel,
};
use crate::graph::{
    coarsen_history, collapse_linear_runs, mainline_chain_ids, CoarsenMode, CoarsenOptions,
    CoarsenedHistory, CollapsedHistory, CondensationKind, CondensationState,
    CondensedFrontRawPatch, CondensedTailPatch, LaneConnection, LaneSolver,
    LinearRunCollapseOptions, MainlineHint, RawCommitNode, RefDecoration, SessionKey,
    SessionMetadata, SolvedCommitRow, SolvedGraphSession, SupernodeKind, HEAD_RAW_BUFFER_CAPACITY,
    TAIL_RAW_BUFFER_CAPACITY,
};

/// Maximum number of boundary cut expansions before falling back to a full walk.
const MAX_BOUNDARY_EXPANSIONS: usize = 32;

/// Collects the sorted, deduplicated pinned commit IDs that a condensation pass
/// treats as protected/uncollapsible boundaries.
pub fn collect_pinned_commit_ids(
    kind: CondensationKind,
    raw_commits: &[RawCommitNode],
    refs: &[RefDecoration],
    head_id: Option<&str>,
    mainline_hint: &MainlineHint,
) -> Vec<String> {
    let mut ids: Vec<String> = Vec::with_capacity(refs.len() + mainline_hint.branch_tips.len() + 3);
    for r in refs {
        if !r.commit_id.is_empty() {
            ids.push(r.commit_id.clone());
        }
    }
    if let Some(head) = head_id.filter(|s| !s.is_empty()) {
        ids.push(head.to_string());
    }
    match kind {
        CondensationKind::LinearCollapse => {
            for tip in &mainline_hint.branch_tips {
                if !tip.is_empty() {
                    ids.push(tip.clone());
                }
            }
            if let Some(fb) = mainline_hint
                .fallback_tip
                .as_deref()
                .filter(|s| !s.is_empty())
            {
                ids.push(fb.to_string());
            }
        }
        CondensationKind::Coarsen => {
            if let Some(anchor) = mainline_chain_ids(raw_commits, mainline_hint)
                .into_iter()
                .next()
            {
                if !anchor.is_empty() {
                    ids.push(anchor);
                }
            }
        }
    }
    ids.sort();
    ids.dedup();
    ids
}

/// Builds a [`CondensationState`] from a freshly condensed full raw window.
pub fn build_condensation_state(
    kind: CondensationKind,
    raw_commits: &[RawCommitNode],
    collapsed_spans: usize,
    collapsed_commits: usize,
    refs: &[RefDecoration],
    head_id: Option<&str>,
    mainline_hint: &MainlineHint,
) -> CondensationState {
    let raw_len = raw_commits.len();
    let head_len = raw_len.min(HEAD_RAW_BUFFER_CAPACITY);
    let tail_start = raw_len.saturating_sub(TAIL_RAW_BUFFER_CAPACITY);
    let pinned_commit_ids =
        collect_pinned_commit_ids(kind, raw_commits, refs, head_id, mainline_hint);
    CondensationState {
        kind,
        raw_len,
        collapsed_spans,
        collapsed_commits,
        head_raw_buffer: raw_commits[..head_len].to_vec(),
        tail_raw_buffer: raw_commits[tail_start..].to_vec(),
        pinned_commit_ids,
    }
}

#[inline]
fn row_entry_raw_id(row: &SolvedCommitRow) -> &str {
    row.supernode
        .as_ref()
        .map(|s| s.head_commit_id.as_str())
        .unwrap_or(row.id.as_str())
}

#[inline]
fn row_tail_raw_id(row: &SolvedCommitRow) -> &str {
    row.supernode
        .as_ref()
        .map(|s| s.tail_commit_id.as_str())
        .or_else(|| row.collapsed_run.as_ref().map(|r| r.end_id.as_str()))
        .unwrap_or(row.id.as_str())
}

#[inline]
fn row_span_counts(row: &SolvedCommitRow) -> (usize, usize) {
    if let Some(sn) = row.supernode.as_ref() {
        (1, sn.commit_count)
    } else if let Some(run) = row.collapsed_run.as_ref() {
        (1, run.count)
    } else {
        (0, 0)
    }
}

struct HeadRowInfo {
    emit_r: usize,
    is_clean_cut_before: bool,
}

/// Attempts bounded boundary re-condensation and incremental prefix splicing
/// onto a cached coarsened or linear-collapsed [`SolvedGraphSession`].
///
/// Returns `Ok(updated_session)` when the splice succeeds with provably exact
/// full-solve parity, or `Err(prior)` whenever any precondition or buffer bound
/// is exceeded so the caller falls back cleanly to a full walk and assembly.
#[allow(clippy::too_many_arguments)]
pub fn try_splice_condensed_session(
    prior: Arc<SolvedGraphSession>,
    new_handle: String,
    new_key: SessionKey,
    prefix: &[RawCommitNode],
    max_commits: usize,
    refs: &[RefDecoration],
    head_id: Option<&str>,
    mainline_hint: &MainlineHint,
    mainline_signature: u64,
    mainline_name_resolver: impl Fn(&str) -> Option<String>,
    pinned_ref_digest: Option<u64>,
    tip_ids: Vec<String>,
    history_rewrite_stamp: Option<u64>,
    coarsen_options: &CoarsenOptions,
    collapse_options: &LinearRunCollapseOptions,
    palette_size: u32,
) -> Result<SolvedGraphSession, Arc<SolvedGraphSession>> {
    let Some(cond) = prior.metadata.condensation.as_ref() else {
        return Err(prior);
    };
    let k = prefix.len();
    let m = prior.len();
    if k == 0 || m == 0 || max_commits == 0 || k >= max_commits {
        return Err(prior);
    }

    let old_raw_len = cond.raw_len;
    let new_raw_len = old_raw_len.saturating_add(k).min(max_commits);
    let dropped_tail_raw = old_raw_len.saturating_add(k).saturating_sub(max_commits);

    // Ensure the active condensation mode is unchanged after adding `prefix`.
    let run_linear = collapse_options.enabled == Some(true)
        || (!coarsen_options.should_activate(new_raw_len)
            && collapse_options.should_collapse(new_raw_len));
    let run_coarsen = !run_linear && coarsen_options.should_activate(new_raw_len);
    let desired_kind = if run_linear {
        CondensationKind::LinearCollapse
    } else if run_coarsen {
        CondensationKind::Coarsen
    } else {
        return Err(prior);
    };
    if cond.kind != desired_kind {
        return Err(prior);
    }
    if cond.head_raw_buffer.is_empty() {
        return Err(prior);
    }
    if dropped_tail_raw > 0 && dropped_tail_raw >= cond.tail_raw_buffer.len() {
        return Err(prior);
    }

    // 1. Index `prefix` and `head_raw_buffer`, checking for duplicate/empty IDs.
    let mut prefix_index: HashMap<&str, usize> = HashMap::with_capacity(k);
    for (idx, c) in prefix.iter().enumerate() {
        if c.id.is_empty() || prefix_index.insert(c.id.as_str(), idx).is_some() {
            return Err(prior);
        }
    }
    let mut head_raw_index: HashMap<&str, usize> =
        HashMap::with_capacity(cond.head_raw_buffer.len());
    for (idx, c) in cond.head_raw_buffer.iter().enumerate() {
        if c.id.is_empty() || prefix_index.contains_key(c.id.as_str()) {
            return Err(prior);
        }
        head_raw_index.entry(c.id.as_str()).or_insert(idx);
    }

    // 2. Find `min_raw_cut` strictly below all prefix parent attachments.
    let mut min_raw_cut: usize = 0;
    for (i, c) in prefix.iter().enumerate() {
        for p in &c.parent_ids {
            if p.is_empty() {
                continue;
            }
            if let Some(&pr) = prefix_index.get(p.as_str()) {
                if pr <= i {
                    return Err(prior);
                }
                continue;
            }
            if let Some(&r) = head_raw_index.get(p.as_str()) {
                min_raw_cut = min_raw_cut.max(r + 1);
            } else if cond.head_raw_buffer.len() < old_raw_len {
                // Parent may sit deeper than `head_raw_buffer`; fall back.
                return Err(prior);
            }
        }
    }

    // 3. Check mainline continuity on `prefix ++ head_raw_buffer` and compute
    //    new pinned commit IDs.
    let Some(old_mainline_id) = prior.metadata.mainline_id.as_deref() else {
        return Err(prior);
    };
    let old_ml_raw_id = prior.row(0).and_then(|_| {
        // Find the raw entry ID of `old_mainline_id` in `head_raw_buffer`.
        if head_raw_index.contains_key(old_mainline_id) {
            Some(old_mainline_id)
        } else {
            // `old_mainline_id` could be a supernode span_id if mainline
            // anchor was somehow a supernode (should never happen since
            // anchor is protected, but check defensively).
            None
        }
    });
    let Some(old_ml_raw_id) = old_ml_raw_id else {
        return Err(prior);
    };
    let old_ml_raw_idx = *head_raw_index.get(old_ml_raw_id).unwrap();

    // Verify new mainline tip extends strictly through `prefix` into `old_ml_raw_id`.
    let lookup_combined_raw = |id: &str| -> Option<usize> {
        if id.is_empty() {
            return None;
        }
        if let Some(&r) = prefix_index.get(id) {
            return Some(r);
        }
        head_raw_index.get(id).map(|&r| k + r)
    };
    let first_parent_combined_raw = |idx: usize| -> Option<usize> {
        let p = if idx < k {
            prefix[idx].parent_ids.first()?
        } else {
            cond.head_raw_buffer[idx - k].parent_ids.first()?
        };
        lookup_combined_raw(p).filter(|&r| r > idx)
    };
    let old_ml_combined = k + old_ml_raw_idx;
    let chain_reaches_raw = |start: usize, target: usize| -> bool {
        let mut cur = start;
        while cur < target {
            if cur >= k {
                // Do not allow mainline to jump through a different `old_raw`
                // commit before hitting `old_ml_raw_id`.
                return false;
            }
            match first_parent_combined_raw(cur) {
                Some(next) => cur = next,
                None => return false,
            }
        }
        cur == target
    };

    let anchor_combined = mainline_hint
        .branch_tips
        .iter()
        .find_map(|id| lookup_combined_raw(id))
        .or_else(|| {
            mainline_hint
                .fallback_tip
                .as_deref()
                .and_then(lookup_combined_raw)
        })
        .unwrap_or(0);
    let mut ml_tip_combined = anchor_combined;
    let mut extended = true;
    while extended {
        extended = false;
        for id in &mainline_hint.branch_tips {
            let Some(r) = lookup_combined_raw(id) else {
                continue;
            };
            if r < ml_tip_combined && chain_reaches_raw(r, ml_tip_combined) {
                ml_tip_combined = r;
                extended = true;
            }
        }
    }
    if ml_tip_combined > old_ml_combined || !chain_reaches_raw(ml_tip_combined, old_ml_combined) {
        return Err(prior);
    }
    let new_ml_anchor_id = if ml_tip_combined < k {
        prefix[ml_tip_combined].id.as_str()
    } else {
        cond.head_raw_buffer[ml_tip_combined - k].id.as_str()
    };
    if ml_tip_combined < old_ml_combined {
        min_raw_cut = min_raw_cut.max(old_ml_raw_idx + 1);
    }

    // Collect new pinned commit IDs and diff against `cond.pinned_commit_ids`.
    let mut new_pinned_ids: Vec<String> =
        Vec::with_capacity(refs.len() + mainline_hint.branch_tips.len() + 3);
    for r in refs {
        if !r.commit_id.is_empty() {
            new_pinned_ids.push(r.commit_id.clone());
        }
    }
    if let Some(head) = head_id.filter(|s| !s.is_empty()) {
        new_pinned_ids.push(head.to_string());
    }
    match cond.kind {
        CondensationKind::LinearCollapse => {
            for tip in &mainline_hint.branch_tips {
                if !tip.is_empty() {
                    new_pinned_ids.push(tip.clone());
                }
            }
            if let Some(fb) = mainline_hint
                .fallback_tip
                .as_deref()
                .filter(|s| !s.is_empty())
            {
                new_pinned_ids.push(fb.to_string());
            }
        }
        CondensationKind::Coarsen => {
            if !new_ml_anchor_id.is_empty() {
                new_pinned_ids.push(new_ml_anchor_id.to_string());
            }
        }
    }
    new_pinned_ids.sort();
    new_pinned_ids.dedup();

    // Every commit whose pinned status changed (`old XOR new`) must lie inside
    // `prefix ++ head_raw_buffer[0..raw_cut]`.
    let old_pinned_set: HashSet<&str> = cond.pinned_commit_ids.iter().map(String::as_str).collect();
    let new_pinned_set: HashSet<&str> = new_pinned_ids.iter().map(String::as_str).collect();
    for id in old_pinned_set.symmetric_difference(&new_pinned_set) {
        if prefix_index.contains_key(id) {
            continue;
        }
        if let Some(&r) = head_raw_index.get(id) {
            min_raw_cut = min_raw_cut.max(r + 1);
        } else {
            // Changed ref/HEAD/mainline pin landed below `head_raw_buffer`
            // (or inside a deep collapsed span); fall back cleanly.
            return Err(prior);
        }
    }

    // 4. Map `prior` rows in the head zone to raw indices and identify clean cuts.
    let kept_old_raw_end = old_raw_len - dropped_tail_raw;
    let mut head_rows: Vec<HeadRowInfo> = Vec::new();
    let mut running_max_tail: Option<usize> = Some(0);
    for j in 0..m {
        let Some(row) = prior.row(j) else {
            break;
        };
        let entry_id = row_entry_raw_id(row);
        let Some(&emit_r) = head_raw_index.get(entry_id) else {
            break;
        };
        let is_clean_cut_before = j > 0
            && emit_r < kept_old_raw_end
            && running_max_tail.is_some_and(|max_t| max_t < emit_r);
        head_rows.push(HeadRowInfo {
            emit_r,
            is_clean_cut_before,
        });
        let tail_id = row_tail_raw_id(row);
        if let Some(&tail_r) = head_raw_index.get(tail_id) {
            running_max_tail = running_max_tail.map(|cur| cur.max(tail_r));
        } else {
            running_max_tail = None;
        }
    }

    let find_clean_cut_from = |min_row: usize, min_raw: usize| -> Option<usize> {
        (min_row..head_rows.len())
            .find(|&j| head_rows[j].is_clean_cut_before && head_rows[j].emit_r >= min_raw)
    };

    let mut cut_row = match find_clean_cut_from(1, min_raw_cut) {
        Some(r) => r,
        None => return Err(prior),
    };

    // 5. Bounded boundary re-condensation loop with automatic cut expansion
    //    whenever a span tries to absorb a non-barrier sentinel.
    enum LocalCondensed {
        Coarsened(CoarsenedHistory),
        Collapsed(CollapsedHistory),
    }

    let mut final_condensed: Option<LocalCondensed> = None;
    let mut final_raw_cut = 0usize;

    for _attempt in 0..MAX_BOUNDARY_EXPANSIONS {
        let raw_cut = head_rows[cut_row].emit_r;
        if raw_cut >= kept_old_raw_end {
            return Err(prior);
        }

        let mut local_raw = Vec::with_capacity(k + raw_cut);
        local_raw.extend_from_slice(prefix);
        local_raw.extend_from_slice(&cond.head_raw_buffer[..raw_cut]);

        // Collect all external in-window parents of `local_raw` by inspecting
        // outgoing connections of `prior[0..cut_row]` targeting `>= cut_row`.
        let mut seen_sentinels: HashSet<String> = HashSet::new();
        let mut sentinel_row_map: HashMap<String, usize> = HashMap::new();
        let mut coarsen_sentinels: Vec<CoarsenBoundarySentinel> = Vec::new();
        let mut collapse_sentinels: Vec<CollapseBoundarySentinel> = Vec::new();

        for j in 0..cut_row {
            let Some(row) = prior.row(j) else {
                return Err(prior);
            };
            for conn in &row.connections {
                if conn.is_dangling {
                    continue;
                }
                let target_row = j + conn.to_row_offset as usize;
                if target_row < cut_row || target_row >= m {
                    continue;
                }
                let Some(t_row) = prior.row(target_row) else {
                    return Err(prior);
                };
                let raw_id = row_entry_raw_id(t_row).to_string();
                if !seen_sentinels.insert(raw_id.clone()) {
                    continue;
                }
                sentinel_row_map.insert(raw_id.clone(), target_row);
                let is_pinned = new_pinned_set.contains(raw_id.as_str());
                let has_dangling = t_row.connections.iter().any(|c| c.is_dangling);
                let cannot_absorb_branch = is_pinned || t_row.is_mainline || has_dangling;
                let cannot_absorb_linear = is_pinned
                    || t_row.parent_ids.len() != 1
                    || has_dangling
                    || t_row
                        .supernode
                        .as_ref()
                        .is_some_and(|s| s.kind == SupernodeKind::MergedSideBranch);
                match cond.kind {
                    CondensationKind::Coarsen => {
                        coarsen_sentinels.push(CoarsenBoundarySentinel {
                            raw_id,
                            rewrite_to_id: t_row.supernode.as_ref().map(|s| s.span_id.clone()),
                            cannot_absorb_branch,
                            cannot_absorb_linear,
                        });
                    }
                    CondensationKind::LinearCollapse => {
                        collapse_sentinels.push(CollapseBoundarySentinel {
                            raw_id,
                            cannot_absorb_linear,
                        });
                    }
                }
            }
        }

        match cond.kind {
            CondensationKind::Coarsen => {
                match coarsen_history_bounded(
                    &local_raw,
                    &coarsen_sentinels,
                    refs,
                    head_id,
                    mainline_hint,
                    coarsen_options,
                ) {
                    BoundedCoarsenOutcome::Condensed(hist) => {
                        final_raw_cut = raw_cut;
                        final_condensed = Some(LocalCondensed::Coarsened(hist));
                        break;
                    }
                    BoundedCoarsenOutcome::BoundaryTouched(touched_id) => {
                        let Some(&touched_row) = sentinel_row_map.get(&touched_id) else {
                            return Err(prior);
                        };
                        let Some(next_cut) = find_clean_cut_from(touched_row + 1, raw_cut + 1)
                        else {
                            return Err(prior);
                        };
                        cut_row = next_cut;
                    }
                }
            }
            CondensationKind::LinearCollapse => {
                match collapse_linear_runs_bounded(
                    &local_raw,
                    &collapse_sentinels,
                    &new_pinned_set,
                    collapse_options,
                ) {
                    BoundedCollapseOutcome::Collapsed(hist) => {
                        final_raw_cut = raw_cut;
                        final_condensed = Some(LocalCondensed::Collapsed(hist));
                        break;
                    }
                    BoundedCollapseOutcome::BoundaryTouched(touched_id) => {
                        let Some(&touched_row) = sentinel_row_map.get(&touched_id) else {
                            return Err(prior);
                        };
                        let Some(next_cut) = find_clean_cut_from(touched_row + 1, raw_cut + 1)
                        else {
                            return Err(prior);
                        };
                        cut_row = next_cut;
                    }
                }
            }
        }
    }

    let Some(local_condensed) = final_condensed else {
        return Err(prior);
    };

    // 6. Handle `max_commits` tail truncation from `tail_raw_buffer` if needed.
    let (
        tail_patch,
        new_probe_tail,
        old_tail_spans,
        old_tail_collapsed,
        new_tail_spans,
        new_tail_collapsed,
        tail_cut_row_bound,
    ) = if dropped_tail_raw == 0 {
        (None, prior.metadata.probe_tail.clone(), 0, 0, 0, 0, m)
    } else {
        match build_tail_patch(
            &prior,
            cond,
            dropped_tail_raw,
            cut_row,
            refs,
            head_id,
            mainline_hint,
            &new_pinned_set,
            coarsen_options,
            collapse_options,
        ) {
            Some(built) => (
                Some(built.patch),
                Some(built.new_probe_tail),
                built.old_tail_spans,
                built.old_tail_collapsed,
                built.new_tail_spans,
                built.new_tail_collapsed,
                built.tail_cut_row,
            ),
            None => return Err(prior),
        }
    };

    // 7. Extract condensed prefix commits & metadata, and run incremental lane solver.
    let (
        condensed_prefix,
        condensed_emit_raw,
        mut prefix_supernodes,
        prefix_run_meta,
        new_head_spans,
        new_head_collapsed,
    ) = match local_condensed {
        LocalCondensed::Coarsened(hist) => (
            hist.commits,
            hist.emit_raw_indices,
            hist.supernodes,
            Vec::new(),
            hist.collapsed_spans,
            hist.collapsed_commits,
        ),
        LocalCondensed::Collapsed(hist) => (
            hist.commits,
            hist.emit_raw_indices,
            HashMap::new(),
            hist.run_metadata,
            hist.collapsed_runs,
            hist.collapsed_commits,
        ),
    };

    let mut solver = LaneSolver::new(palette_size);
    let Some(mut solved) = solver.solve_incremental_prefix_replacing_session(
        &condensed_prefix,
        &prior,
        cut_row,
        m,
        mainline_hint,
        prior.metadata.mainline_id.as_deref(),
        prior.metadata.frontier.as_ref(),
    ) else {
        return Err(prior);
    };

    let c = solved.converged_at_old_row;
    if c > tail_cut_row_bound {
        return Err(prior);
    }
    // Also ensure no edge from `0..c` targets `>= tail_cut_row_bound` when a
    // tail patch is present (except edges targeting `tail_cut_row_bound` itself,
    // which are verified unchanged by `build_tail_patch`).
    if tail_patch.is_some() && tail_cut_row_bound < m {
        let local_n = solved.prefix_rows.len();
        let tail_local_idx = condensed_prefix.len() + (tail_cut_row_bound - cut_row);
        for (i, row) in solved.prefix_rows.iter().enumerate() {
            for conn in &row.connections {
                if !conn.is_dangling {
                    let tgt = i + conn.to_row_offset as usize;
                    if tgt > tail_local_idx && i < local_n {
                        return Err(prior);
                    }
                }
            }
        }
    }

    // Attach `supernode` / `collapsed_run` metadata onto the newly condensed
    // prefix rows `0..condensed_prefix.len()`.
    if !prefix_supernodes.is_empty() {
        for row in solved.prefix_rows.iter_mut().take(condensed_prefix.len()) {
            if let Some(meta) = prefix_supernodes.remove(&row.id) {
                row.supernode = Some(meta);
            }
        }
    }
    if prefix_run_meta.len() == condensed_prefix.len() {
        for (row, meta) in solved
            .prefix_rows
            .iter_mut()
            .take(condensed_prefix.len())
            .zip(prefix_run_meta)
        {
            row.collapsed_run = meta;
        }
    }

    // 8. Build `CondensedFrontRawPatch` covering `0..c` so per-block raw
    //    `block_hash` remains exact.
    let c_raw_idx = if c < head_rows.len() {
        head_rows[c].emit_r
    } else if c == m && cond.head_raw_buffer.len() == old_raw_len {
        old_raw_len
    } else {
        return Err(prior);
    };
    if c_raw_idx > cond.head_raw_buffer.len() || c_raw_idx < final_raw_cut {
        return Err(prior);
    }

    let mut new_front_raw = Vec::with_capacity(k + c_raw_idx);
    new_front_raw.extend_from_slice(prefix);
    new_front_raw.extend_from_slice(&cond.head_raw_buffer[..c_raw_idx]);

    let mut new_front_emit_raw_indices = Vec::with_capacity(solved.prefix_rows.len());
    new_front_emit_raw_indices.extend_from_slice(&condensed_emit_raw);
    for row_info in &head_rows[cut_row..c] {
        new_front_emit_raw_indices.push(k + row_info.emit_r);
    }
    let old_head_raw_to_c = cond.head_raw_buffer[..c_raw_idx].to_vec();

    let front_raw_patch = CondensedFrontRawPatch {
        new_front_raw,
        new_front_emit_raw_indices,
        old_head_raw_to_c,
    };

    // 9. Update aggregate span counters, `assembly_notices`, and bounded
    //    head/tail raw buffers.
    let mut old_head_spans = 0usize;
    let mut old_head_collapsed = 0usize;
    for j in 0..cut_row {
        if let Some(row) = prior.row(j) {
            let (s, cnt) = row_span_counts(row);
            old_head_spans += s;
            old_head_collapsed += cnt;
        }
    }
    let total_collapsed_spans = cond
        .collapsed_spans
        .saturating_sub(old_head_spans + old_tail_spans)
        + new_head_spans
        + new_tail_spans;
    let total_collapsed_commits = cond
        .collapsed_commits
        .saturating_sub(old_head_collapsed + old_tail_collapsed)
        + new_head_collapsed
        + new_tail_collapsed;

    let mut assembly_notices = Vec::new();
    match cond.kind {
        CondensationKind::Coarsen => {
            if let Some(note) =
                CoarsenedHistory::format_notice(total_collapsed_spans, total_collapsed_commits)
            {
                assembly_notices.push(note);
            }
        }
        CondensationKind::LinearCollapse => {
            if let Some(note) =
                CollapsedHistory::format_notice(total_collapsed_spans, total_collapsed_commits)
            {
                assembly_notices.push(note);
            }
        }
    }

    let new_head_cap = new_raw_len.min(HEAD_RAW_BUFFER_CAPACITY);
    let mut new_head_raw_buffer = Vec::with_capacity(new_head_cap);
    new_head_raw_buffer.extend_from_slice(&prefix[..k.min(new_head_cap)]);
    let head_remain = new_head_cap.saturating_sub(new_head_raw_buffer.len());
    new_head_raw_buffer
        .extend_from_slice(&cond.head_raw_buffer[..head_remain.min(cond.head_raw_buffer.len())]);

    let new_tail_raw_buffer = if dropped_tail_raw > 0 {
        let keep = cond.tail_raw_buffer.len() - dropped_tail_raw;
        cond.tail_raw_buffer[..keep].to_vec()
    } else if cond.tail_raw_buffer.len() < TAIL_RAW_BUFFER_CAPACITY {
        let target_len = new_raw_len.min(TAIL_RAW_BUFFER_CAPACITY);
        let need_from_prefix = target_len.saturating_sub(cond.tail_raw_buffer.len()).min(k);
        let mut buf = Vec::with_capacity(need_from_prefix + cond.tail_raw_buffer.len());
        buf.extend_from_slice(&prefix[k - need_from_prefix..]);
        buf.extend_from_slice(&cond.tail_raw_buffer);
        buf
    } else {
        cond.tail_raw_buffer.clone()
    };

    let new_mainline_id = solved
        .prefix_rows
        .iter()
        .find(|r| r.is_mainline)
        .map(|r| r.id.clone())
        .or_else(|| prior.metadata.mainline_id.clone());
    let new_mainline_name = new_mainline_id.as_deref().and_then(mainline_name_resolver);
    let new_has_more = old_raw_len.saturating_add(k) > max_commits || prior.metadata.has_more;

    let new_condensation = CondensationState {
        kind: cond.kind,
        raw_len: new_raw_len,
        collapsed_spans: total_collapsed_spans,
        collapsed_commits: total_collapsed_commits,
        head_raw_buffer: new_head_raw_buffer,
        tail_raw_buffer: new_tail_raw_buffer,
        pinned_commit_ids: new_pinned_ids,
    };

    let new_metadata = SessionMetadata {
        tip_ids,
        history_rewrite_stamp,
        mainline_id: new_mainline_id,
        mainline_name: new_mainline_name,
        mainline_signature,
        has_more: new_has_more,
        probe_tail: new_probe_tail,
        pinned_ref_digest,
        is_coarsened_or_collapsed: true,
        assembly_notices,
        window_hash: 0,
        frontier: Some(solved.frontier),
        condensation: Some(new_condensation),
    };

    SolvedGraphSession::apply_incremental_prefix_condensed(
        prior,
        new_handle,
        new_key,
        solved,
        new_metadata,
        Some(front_raw_patch),
        tail_patch,
    )
}

struct BuiltTailPatch {
    patch: CondensedTailPatch,
    new_probe_tail: RawCommitNode,
    tail_cut_row: usize,
    old_tail_spans: usize,
    old_tail_collapsed: usize,
    new_tail_spans: usize,
    new_tail_collapsed: usize,
}

#[allow(clippy::too_many_arguments)]
fn build_tail_patch(
    prior: &SolvedGraphSession,
    cond: &CondensationState,
    dropped_tail_raw: usize,
    head_cut_row: usize,
    refs: &[RefDecoration],
    head_id: Option<&str>,
    mainline_hint: &MainlineHint,
    new_pinned_set: &HashSet<&str>,
    coarsen_options: &CoarsenOptions,
    collapse_options: &LinearRunCollapseOptions,
) -> Option<BuiltTailPatch> {
    let tail_buf = &cond.tail_raw_buffer;
    let t_len = tail_buf.len();
    if dropped_tail_raw == 0 || dropped_tail_raw >= t_len {
        return None;
    }
    let first_dropped_t = t_len - dropped_tail_raw;
    let new_probe_tail = tail_buf[first_dropped_t].clone();

    let mut tail_raw_index: HashMap<&str, usize> = HashMap::with_capacity(t_len);
    for (idx, c) in tail_buf.iter().enumerate() {
        if !c.id.is_empty() {
            tail_raw_index.entry(c.id.as_str()).or_insert(idx);
        }
    }

    // Collect `prior` rows near the bottom whose raw entry IDs sit in `tail_buf`.
    let m = prior.len();
    let mut rev_tail_rows: Vec<(usize, usize, usize)> = Vec::new(); // (row_idx, emit_t, tail_t)
    for j in (head_cut_row + 1..m).rev() {
        let row = prior.row(j)?;
        let entry_id = row_entry_raw_id(row);
        let Some(&emit_t) = tail_raw_index.get(entry_id) else {
            break;
        };
        let tail_id = row_tail_raw_id(row);
        let Some(&tail_t) = tail_raw_index.get(tail_id) else {
            break;
        };
        rev_tail_rows.push((j, emit_t, tail_t));
    }
    rev_tail_rows.reverse();
    if rev_tail_rows.len() < 2 {
        return None;
    }

    // Determine earliest index in `tail_buf` affected by dropping `first_dropped_t..t_len`.
    let mut min_affected_t = first_dropped_t;
    for (idx, c) in tail_buf[..first_dropped_t].iter().enumerate() {
        for p in &c.parent_ids {
            if let Some(&pr) = tail_raw_index.get(p.as_str()) {
                if pr >= first_dropped_t {
                    min_affected_t = min_affected_t.min(idx);
                }
            }
        }
    }
    // Also expand `min_affected_t` to cover any prior span that reaches `>= min_affected_t`.
    for &(_, emit_t, tail_t) in &rev_tail_rows {
        if tail_t >= min_affected_t {
            min_affected_t = min_affected_t.min(emit_t);
        }
    }

    // Find the deepest clean cut `tail_cut_row` strictly above `min_affected_t`
    // where `prior.row(tail_cut_row)` is a normal (non-span) commit, so its
    // commit ID stays invariant and incoming parent pointers from `< tail_cut_row`
    // require zero rewriting.
    let mut running_max_tail = 0usize;
    let mut candidate_cut: Option<(usize, usize)> = None; // (row_idx, emit_t)
    for (pos, &(row_idx, emit_t, tail_t)) in rev_tail_rows.iter().enumerate() {
        let is_clean = pos > 0 && running_max_tail < emit_t;
        let eligible_row = match cond.kind {
            CondensationKind::Coarsen => {
                emit_t < min_affected_t
                    && prior
                        .row(row_idx)
                        .is_some_and(|r| r.supernode.is_none() && r.collapsed_run.is_none())
            }
            CondensationKind::LinearCollapse => {
                emit_t <= min_affected_t
                    && prior.row(row_idx).is_some_and(|r| r.supernode.is_none())
            }
        };
        if is_clean && eligible_row {
            candidate_cut = Some((row_idx, emit_t));
        }
        running_max_tail = running_max_tail.max(tail_t);
    }
    let (tail_cut_row, tail_raw_cut) = candidate_cut?;

    // Check incoming crossing edges at `tail_cut_row`:
    // Every edge must land strictly on `tail_cut_row` (single entry point) so
    // replacing `tail_cut_row..m` never invalidates `to_row_offset` above `tail_cut_row`.
    let crossing = prior.crossing_edges_at(tail_cut_row);
    if crossing.is_empty() || crossing.iter().any(|e| e.target_row != tail_cut_row) {
        return None;
    }

    // For exact lane solving without a global pass, require a single active
    // lane at `tail_cut_row` (the standard mainline tail case).
    let (active_lanes, active_colors) = prior.active_lanes_at(tail_cut_row);
    if active_lanes.len() != 1 {
        return None;
    }
    let tail_lane = active_lanes[0];
    let tail_color = active_colors[0];
    let tail_is_mainline = prior.row(tail_cut_row)?.is_mainline;

    // Prepend dummy pinned child nodes for each incoming crossing edge so
    // `in_degree` / `children_of` of `tail_cut_row` is exact.
    let kept_tail_raw = &tail_buf[tail_raw_cut..first_dropped_t];
    if kept_tail_raw.is_empty() {
        return None;
    }
    let entry_id = kept_tail_raw[0].id.clone();
    let dummy_count = crossing.len();
    let mut local_tail_input = Vec::with_capacity(dummy_count + kept_tail_raw.len());
    let mut dummy_ids = Vec::with_capacity(dummy_count);
    for d in 0..dummy_count {
        let did = format!("__waylode_tail_in_{d}");
        local_tail_input.push(RawCommitNode {
            id: did.clone(),
            parent_ids: vec![entry_id.clone()],
            timestamp: 0,
            author_name: String::new(),
            author_email: String::new(),
            summary: String::new(),
        });
        dummy_ids.push(did);
    }
    local_tail_input.extend_from_slice(kept_tail_raw);

    let (
        new_tail_commits,
        new_tail_emit_raw,
        mut tail_supernodes,
        tail_run_meta,
        new_tail_spans,
        new_tail_collapsed,
    ) = match cond.kind {
        CondensationKind::Coarsen => {
            let mut forced_opts = coarsen_options.clone();
            forced_opts.mode = CoarsenMode::On;
            forced_opts.threshold = 0;
            let mut local_refs = refs.to_vec();
            for did in &dummy_ids {
                local_refs.push(RefDecoration {
                    name: did.clone(),
                    commit_id: did.clone(),
                    kind: crate::graph::RefKind::Tag,
                    is_head: false,
                    remote: None,
                });
            }
            let local_hint = if tail_is_mainline {
                MainlineHint {
                    branch_tips: vec![entry_id.clone()],
                    fallback_tip: None,
                }
            } else {
                mainline_hint.clone()
            };
            let hist = coarsen_history(
                &local_tail_input,
                &local_refs,
                head_id,
                &local_hint,
                &forced_opts,
            );
            if hist.commits.len() <= dummy_count {
                return None;
            }
            let emit: Vec<usize> = hist.emit_raw_indices[dummy_count..]
                .iter()
                .map(|&r| r - dummy_count)
                .collect();
            (
                hist.commits[dummy_count..].to_vec(),
                emit,
                hist.supernodes,
                Vec::new(),
                hist.collapsed_spans,
                hist.collapsed_commits,
            )
        }
        CondensationKind::LinearCollapse => {
            let mut forced_opts = collapse_options.clone();
            forced_opts.enabled = Some(true);
            forced_opts.row_threshold = 0;
            let mut local_pinned: HashSet<&str> = new_pinned_set.clone();
            for did in &dummy_ids {
                local_pinned.insert(did.as_str());
            }
            let hist = collapse_linear_runs(&local_tail_input, &local_pinned, &forced_opts);
            if hist.commits.len() <= dummy_count {
                return None;
            }
            let emit: Vec<usize> = hist.emit_raw_indices[dummy_count..]
                .iter()
                .map(|&r| r - dummy_count)
                .collect();
            (
                hist.commits[dummy_count..].to_vec(),
                emit,
                HashMap::new(),
                hist.run_metadata[dummy_count..].to_vec(),
                hist.collapsed_runs,
                hist.collapsed_commits,
            )
        }
    };

    // Verify `new_tail_commits[0]` kept `entry_id` and that `new_tail_commits`
    // is a pure single-lane chain on `(tail_lane, tail_color)`.
    if new_tail_commits.is_empty() || new_tail_commits[0].id != entry_id {
        return None;
    }
    let t_out = new_tail_commits.len();
    for (idx, c) in new_tail_commits.iter().enumerate() {
        if c.parent_ids.len() > 1 {
            return None;
        }
        if idx + 1 < t_out {
            if c.parent_ids.first().map(String::as_str)
                != Some(new_tail_commits[idx + 1].id.as_str())
            {
                return None;
            }
        }
    }

    // Build exact `SolvedCommitRow`s for the single-lane tail chain.
    let mut tail_rows = Vec::with_capacity(t_out);
    for (idx, c) in new_tail_commits.into_iter().enumerate() {
        let is_root = c.parent_ids.is_empty();
        let connections = if is_root {
            Vec::new()
        } else if idx + 1 < t_out {
            vec![LaneConnection {
                from_lane: tail_lane,
                to_lane: tail_lane,
                to_row_offset: 1,
                is_merge: false,
                color_index: tail_color,
                is_dangling: false,
            }]
        } else {
            vec![LaneConnection {
                from_lane: tail_lane,
                to_lane: tail_lane,
                to_row_offset: 1,
                is_merge: false,
                color_index: tail_color,
                is_dangling: true,
            }]
        };
        let supernode = tail_supernodes.remove(&c.id);
        let collapsed_run = tail_run_meta.get(idx).cloned().flatten();
        tail_rows.push(SolvedCommitRow {
            id: c.id,
            parent_ids: c.parent_ids,
            summary: c.summary,
            author_name: c.author_name,
            author_email: c.author_email,
            timestamp: c.timestamp,
            lane: tail_lane,
            color_index: tail_color,
            connections,
            is_merge: false,
            is_root,
            is_mainline: tail_is_mainline,
            collapsed_run,
            supernode,
        });
    }

    let mut old_tail_spans = 0usize;
    let mut old_tail_collapsed = 0usize;
    for j in tail_cut_row..m {
        if let Some(row) = prior.row(j) {
            let (s, cnt) = row_span_counts(row);
            old_tail_spans += s;
            old_tail_collapsed += cnt;
        }
    }

    let mut crossing_lane_ends = BTreeMap::new();
    crossing_lane_ends.insert(tail_lane, tail_rows.len());

    Some(BuiltTailPatch {
        patch: CondensedTailPatch {
            tail_cut_old_row: tail_cut_row,
            tail_rows,
            tail_emit_raw_indices: new_tail_emit_raw,
            new_tail_raw: kept_tail_raw.to_vec(),
            old_tail_raw: tail_buf[tail_raw_cut..].to_vec(),
            tail_segments: Vec::new(),
            crossing_lane_ends,
        },
        new_probe_tail,
        tail_cut_row,
        old_tail_spans,
        old_tail_collapsed,
        new_tail_spans,
        new_tail_collapsed,
    })
}
