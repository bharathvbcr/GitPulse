// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Commit graph assembly: the payload, mainline anchoring, lane solving, stack hierarchy.

use super::*;
use crate::graph::{
    encode_commit_graph_slice, global_graph_cache, next_session_handle, reorder_mainline_first,
    resolve_lane_policy, topo_sort_in_window, CommitGraphSlice, GraphOrder, LaneLayout, LanePolicy,
    LaneSolver, MainlineHint, SessionKey, SessionMetadata, SolvedCommitRow, SolvedGraph,
    SolvedGraphSession, DEFAULT_VIEWPORT_SLICE_ROWS,
};
pub use crate::graph::{window_key_from_session, window_key_with_digest};
use crate::ipc_error::{CommandError, IpcErrorKind};
use crate::storage::commit_graph::CommitGraphState;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

static FULL_HISTORY_WALKS_BY_REPO: OnceLock<Mutex<HashMap<String, usize>>> = OnceLock::new();

/// Returns the number of full `GitReader::read_commit_history_paged_with_refs`
/// walks executed for `repo_path` in this process. Used by integration tests
/// to verify that incremental prefix splices execute zero full `git log` walks.
pub fn commit_graph_full_walk_count_for_repo(repo_path: &str) -> usize {
    FULL_HISTORY_WALKS_BY_REPO
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .ok()
        .and_then(|map| map.get(repo_path).copied())
        .unwrap_or(0)
}

fn record_full_history_walk(repo_path: &str) {
    if let Ok(mut map) = FULL_HISTORY_WALKS_BY_REPO
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
    {
        *map.entry(repo_path.to_string()).or_insert(0) += 1;
    }
}

pub use crate::graph::assemble::{
    assemble_commit_graph, assemble_commit_graph_full, assemble_commit_graph_full_solved,
    assemble_commit_graph_solved, assemble_commit_graph_with_coarsening,
    assemble_commit_graph_with_hints, assemble_commit_graph_with_options,
    decode_commit_graph_payload, encode_commit_graph_payload, encode_solved_commit_graph_payload,
    resolve_mainline_hint, CommitGraphPayload, GraphNotes, ResolvedMainline,
    SolvedCommitGraphPayload, MAINLINE_NAME_FALLBACKS,
};

/// A failed `git rev-parse HEAD` on a branch with no commits yet (a brand-new
/// repository, or `git checkout --orphan`) is a true statement about the
/// repository, not a probe GitPulse failed to run, so it belongs in `notices`
/// rather than the diagnostics ring. The classifier is the one
/// `git_reader` uses; a damaged ref that prints the same words is not unborn.
use crate::engine::git_reader::head_is_unborn;

pub(super) const UNBORN_HEAD_NOTICE: &str =
    "This repository has no commits yet, so the graph has no HEAD marker.";

/// Fetches a viewport slice `[start_row .. start_row + count]` from a cached
/// solved commit-graph session as a `GPBG` v1 binary frame, along with boundary
/// active-lane state and exact crossing edges entering `start_row`.
#[tauri::command(async)]
pub async fn cmd_get_commit_graph_slice(
    handle: String,
    start_row: usize,
    count: usize,
) -> Result<tauri::ipc::Response, IpcError> {
    let bytes = off_thread(move || {
        let slice = commit_graph_slice(&handle, start_row, count)?;
        Ok(encode_commit_graph_slice(&slice))
    })
    .await?;
    Ok(tauri::ipc::Response::new(bytes))
}

/// Synchronous inner implementation of [`cmd_get_commit_graph_slice`], testable
/// without spawning onto the Tauri blocking pool.
pub fn commit_graph_slice(
    handle: &str,
    start_row: usize,
    count: usize,
) -> Result<CommitGraphSlice, CommandError> {
    let session = {
        let mut cache = global_graph_cache()
            .lock()
            .map_err(|_| CommandError::from("graph session cache lock poisoned"))?;
        cache.get_by_handle(handle)
    };
    let Some(session) = session else {
        return Err(CommandError::typed(
            IpcErrorKind::GraphSessionEvicted,
            format!("graph session evicted: handle {handle} not found"),
        ));
    };
    Ok(session.slice(start_row, count))
}
/// One page of solved graph rows, with the refs that decorate them.
///
/// `ref_scope` decides which refs seed the walk AND which refs get labelled —
/// one answer for both, so the graph cannot draw a lane it has no name for
/// (see [`crate::graph::ref_scope`]). `None` means the named set: branches,
/// remote-tracking branches, tags and HEAD.
///
/// `known_token` is the [`CommitGraphPayload::graph_token`] of the page the
/// client already holds for this same view. When it still names the
/// repository's state the answer is `unchanged`: no history walk, no lane
/// solve, no rows on the wire. It only ever short-circuits — a page is always
/// one lane solve over its whole window, never stitched from two.
///
/// `viewport_rows`, when `Some(n)`, retains the full solved graph in the
/// bounded backend LRU cache and returns only the initial `0..n` slice on the
/// wire alongside `handle`, `total_rows`, and `max_lane`.
///
/// `graph_order` is the order commits are listed in; `None` is the topological
/// one. `lane_layout` is how branches are placed in columns; `None` is the
/// compact layout. A value this build does not know is refused, as for
/// `ref_scope`.
// The IPC arguments are flat, as for the other wide commands (cmd_add_worktree,
// cmd_terminal_spawn): request_id (read cancellation), known_token (graph
// token), and viewport_rows (server-side viewport windowing) joined the command.
#[tauri::command(async)]
#[allow(clippy::too_many_arguments)]
pub async fn cmd_get_commit_graph(
    repo_path: String,
    max_commits: usize,
    query: Option<String>,
    revision: Option<String>,
    skip: Option<usize>,
    ref_scope: Option<RefScope>,
    request_id: Option<String>,
    known_token: Option<String>,
    coarsen_mode: Option<CoarsenMode>,
    expanded_span_ids: Option<Vec<String>>,
    max_refs: Option<usize>,
    pinned_refs: Option<Vec<String>>,
    collapse_linear_runs: Option<bool>,
    expanded_runs: Option<Vec<String>>,
    viewport_rows: Option<usize>,
    graph_order: Option<GraphOrder>,
    lane_layout: Option<LaneLayout>,
    allow_provisional: Option<bool>,
) -> Result<tauri::ipc::Response, IpcError> {
    // Registered before the body is queued, so a cancel that arrives while
    // the walk waits for a pool thread still finds it. Only the history walk
    // (the long pole) is cancellable; the short probes beside it run on.
    let read = ReadScope::open(request_id.as_deref());
    let bytes = off_thread(move || {
        // In force on the pool thread; `commit_graph_page` carries it into the
        // walk, whether the walk runs beside the probes or after them.
        let _cancellable = read.enter();
        let payload = commit_graph_page_full_wire(
            repo_path,
            max_commits,
            query,
            revision,
            skip,
            ref_scope,
            known_token,
            coarsen_mode,
            expanded_span_ids,
            max_refs,
            pinned_refs,
            collapse_linear_runs,
            expanded_runs,
            viewport_rows,
            graph_order,
            lane_layout,
            allow_provisional,
        )?;
        Ok(payload.encode_binary())
    })
    .await?;
    Ok(tauri::ipc::Response::new(bytes))
}

/// A token names a graph page by four hashes and the second it was issued.
///
/// * **view**: the arguments the page was asked for (repository, window size,
///   query, ref scope), so a token for one window cannot answer for another.
/// * **stamp**: the settled fingerprint of the files that rewrite history
///   (`shallow`, grafts, replace refs) or change how refs resolve (config,
///   packed and reftable stores) and of every loose ref. It must be settled:
///   within the filesystem's timestamp tick a write is indistinguishable from
///   the state stamped.
/// * **content**: the ref tips the page starts from (HEAD, decorations, default
///   branch, notices), compared by content. A degraded facet (any warning) has
///   none, so a probe that failed is retried on the next reload instead of
///   being answered `unchanged` forever.
/// * **window**: the commits the walk returned (every field of every row it
///   read, the has_more probe included) and what anchors the mainline, so a
///   ref change that moved nothing the page draws is recognised after the walk
///   without a lane solve or a row on the wire; see [`window_key`]. Absent
///   (zero) for a filtered view, whose notices come from assembly.
///
/// The first two are known before anything is read, which is what lets a
/// request decide whether the token can still hold without waiting for the
/// probes; see [`token_may_hold`].
struct TokenParts<'a> {
    view: &'a str,
    stamp: &'a str,
    content: &'a str,
    window: &'a str,
    issued: u64,
}

/// Hex digits per hash in a token.
const HASH_HEX: usize = 16;

fn split_token(token: &str) -> Option<TokenParts<'_>> {
    let (hashes, issued) = token.split_once('-')?;
    if hashes.len() != 4 * HASH_HEX || !hashes.is_ascii() {
        return None;
    }
    Some(TokenParts {
        view: &hashes[..HASH_HEX],
        stamp: &hashes[HASH_HEX..2 * HASH_HEX],
        content: &hashes[2 * HASH_HEX..3 * HASH_HEX],
        window: &hashes[3 * HASH_HEX..],
        issued: issued.parse().ok()?,
    })
}

fn hex(hash: u64) -> String {
    format!("{hash:016x}")
}

fn hash_of(parts: impl std::hash::Hash) -> u64 {
    use std::hash::Hasher;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    parts.hash(&mut hasher);
    hasher.finish()
}

/// The hash of the arguments a page is asked for, including coarsening mode
/// and canonicalized expanded span IDs so toggling coarsening or expanding a
/// span invalidates `graph_token`.
#[cfg(test)]
pub(super) fn view_key(
    repo_path: &str,
    max_commits: usize,
    query: Option<&str>,
    ref_scope: RefScope,
    coarsen_mode: CoarsenMode,
    expanded_span_ids: &[String],
) -> u64 {
    view_key_with_options(
        repo_path,
        max_commits,
        query,
        ref_scope,
        coarsen_mode,
        expanded_span_ids,
        &crate::graph::RefScopeBounds::auto(),
        &crate::graph::LinearRunCollapseOptions::auto(),
        GraphOrder::default(),
        LaneLayout::default(),
        false,
    )
}

/// The hash of the full page request arguments, including coarsening mode,
/// expanded spans, bounded ref-scope settings, linear-run collapse/expansion
/// options, the commit order, the lane layout, and provisional walk mode, so
/// `graph_token` and `global_graph_cache` caching stays exact across all toggles.
#[allow(clippy::too_many_arguments)]
pub(super) fn view_key_with_options(
    repo_path: &str,
    max_commits: usize,
    query: Option<&str>,
    ref_scope: RefScope,
    coarsen_mode: CoarsenMode,
    expanded_span_ids: &[String],
    bounds: &crate::graph::RefScopeBounds,
    collapse: &crate::graph::LinearRunCollapseOptions,
    graph_order: GraphOrder,
    lane_layout: LaneLayout,
    provisional: bool,
) -> u64 {
    let mut canonical_spans: Vec<&str> = expanded_span_ids.iter().map(String::as_str).collect();
    canonical_spans.sort_unstable();
    canonical_spans.dedup();
    hash_of((
        repo_path,
        max_commits,
        query,
        ref_scope == RefScope::All,
        coarsen_mode,
        canonical_spans,
        bounds.max_refs,
        &bounds.pinned_refs,
        collapse.enabled,
        &collapse.expanded_runs,
        graph_order,
        lane_layout,
        provisional,
    ))
}

/// The hash of the ref tips a page starts from, or `None` when the page cannot
/// be vouched for (any warning).
fn content_key(
    head_id: Option<&str>,
    refs: &[RefDecoration],
    default_branch: Option<&str>,
    notes: &GraphNotes,
) -> Option<u64> {
    if !notes.warnings.is_empty() {
        return None;
    }
    let refs = serde_json::to_vec(refs).ok()?;
    Some(hash_of((head_id, &refs, default_branch, &notes.notices)))
}

fn issued_token(view: u64, stamp: u64, content: u64, window: u64, issued: u64) -> String {
    format!(
        "{}{}{}{}-{issued}",
        hex(view),
        hex(stamp),
        hex(content),
        hex(window)
    )
}

/// Hashes the refs that anchor the straight mainline column and the HEAD
/// branch label, so `window_unchanged` checks can detect mainline shifts in O(|refs|).
fn mainline_signature(
    refs: &[RefDecoration],
    default_branch: Option<&str>,
    head_id: Option<&str>,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let mainline = resolve_mainline_hint(refs, default_branch, head_id);
    mainline.tips.hash(&mut hasher);
    mainline.hint.fallback_tip.hash(&mut hasher);
    refs.iter()
        .find(|r| r.is_head)
        .map(|r| r.name.as_str())
        .hash(&mut hasher);
    hasher.finish()
}

/// Deterministic digest of the sorted, deduplicated set of commit IDs pinned by
/// refs, HEAD, or the mainline hint.
///
/// Coarsening (`coarsen_history`) and linear-run collapsing
/// (`collapse_linear_runs`) only depend on WHICH commit IDs are protected from
/// collapsing — not on ref names or multiple refs pointing at the same commit.
/// Equal digests guarantee identical span boundaries on ref-only moves above
/// `DEFAULT_COARSEN_THRESHOLD`.
fn pinned_ref_boundary_digest(
    refs: &[RefDecoration],
    head_id: Option<&str>,
    mainline_hint: &MainlineHint,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut pinned: Vec<&str> =
        Vec::with_capacity(refs.len() + mainline_hint.branch_tips.len() + 2);
    for r in refs {
        if !r.commit_id.is_empty() {
            pinned.push(r.commit_id.as_str());
        }
    }
    if let Some(head) = head_id.filter(|h| !h.is_empty()) {
        pinned.push(head);
    }
    for tip in &mainline_hint.branch_tips {
        if !tip.is_empty() {
            pinned.push(tip.as_str());
        }
    }
    if let Some(fb) = mainline_hint
        .fallback_tip
        .as_deref()
        .filter(|s| !s.is_empty())
    {
        pinned.push(fb);
    }
    pinned.sort_unstable();
    pinned.dedup();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    pinned.hash(&mut hasher);
    hasher.finish()
}

/// True when `known` was issued for this view, is still fresh and names this
/// window, whatever refs have moved since.
fn token_names_window(known: &str, view: u64, window: u64) -> bool {
    split_token(known).is_some_and(|parts| {
        parts.view == hex(view) && parts.window == hex(window) && token_fresh(parts.issued)
    })
}

/// Seconds since the Unix epoch on the clock the ref cache judges stamps by.
fn issue_seconds() -> u64 {
    crate::engine::ref_cache::wall_now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// True while a token is younger than the ref cache's TTL. The stamp cannot
/// see everything a graph is a function of (a file pulled in by `include.path`
/// can switch off replace refs without touching any stamped file), which is
/// why the ref cache bounds every answer by [`crate::engine::ref_cache::TTL`];
/// a token carries the same bound. An issue time in the future (the clock
/// stepped back) is not trusted. Judged on the clock a test can pin.
fn token_fresh(issued: u64) -> bool {
    issue_seconds()
        .checked_sub(issued)
        .is_some_and(|age| age < crate::engine::ref_cache::TTL.as_secs())
}

/// Whether `known` can still hold for this request, from what is known before
/// any probe runs: the same view, the same stamp, not expired. A request whose
/// token fails this is certain to be answered in full, so it starts its walk at
/// once beside the probes, exactly as a request with no token does; only a
/// token that passes waits for the probes to compare tip content. This is one
/// comparison of a stamp already read, not a second read of anything.
pub(super) fn token_may_hold(known: &str, view: u64, stamp: u64) -> bool {
    split_token(known).is_some_and(|parts| {
        parts.view == hex(view) && parts.stamp == hex(stamp) && token_fresh(parts.issued)
    })
}

/// True when `known` names exactly this view, stamp and tip content and is
/// still fresh.
fn token_names(known: &str, view: u64, stamp: u64, content: u64) -> bool {
    split_token(known).is_some_and(|parts| {
        parts.view == hex(view)
            && parts.stamp == hex(stamp)
            && parts.content == hex(content)
            && token_fresh(parts.issued)
    })
}

/// The settled fingerprint of the files [`graph_token`] stands on, read now.
pub(super) fn graph_stamp(repo_path: &str, ref_scope: RefScope) -> Option<u64> {
    crate::engine::ref_cache::stamp(
        Path::new(repo_path),
        crate::graph::decoration_patterns(ref_scope),
    )?
    .settled_fingerprint()
}

/// Maximum incremental prefix commits spliced before falling back to a full walk.
const SPLICE_PREFIX_CAP: usize = 512;

/// Returns `(entries, total_bytes, total_rows)` currently held in the unified
/// bounded commit-graph session cache (`global_graph_cache`), for diagnostics
/// and bounds verification tests.
pub fn graph_window_cache_stats() -> (usize, usize, usize) {
    let guard = global_graph_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    (guard.len(), guard.total_bytes(), guard.total_rows())
}

fn collect_tip_ids(refs: &[RefDecoration], head_id: Option<&str>) -> Vec<String> {
    let mut tips: Vec<String> = refs
        .iter()
        .filter(|r| !r.commit_id.is_empty())
        .map(|r| r.commit_id.clone())
        .collect();
    if let Some(head) = head_id.filter(|h| !h.is_empty()) {
        tips.push(head.to_string());
    }
    tips.sort();
    tips.dedup();
    tips
}

fn raw_from_solved_row(row: &SolvedCommitRow) -> RawCommitNode {
    RawCommitNode {
        id: row.id.clone(),
        parent_ids: row.parent_ids.clone(),
        timestamp: row.timestamp,
        author_name: row.author_name.clone(),
        author_email: row.author_email.clone(),
        summary: row.summary.clone(),
    }
}

enum CommitGraphWirePayload {
    Sparse(SolvedCommitGraphPayload),
    Dense(CommitGraphPayload),
}

impl CommitGraphWirePayload {
    fn encode_binary(&self) -> Vec<u8> {
        match self {
            Self::Sparse(p) => encode_solved_commit_graph_payload(p),
            Self::Dense(p) => encode_commit_graph_payload(p),
        }
    }

    #[cfg(test)]
    fn into_payload(self) -> CommitGraphPayload {
        match self {
            Self::Sparse(p) => p.into_payload(),
            Self::Dense(p) => p,
        }
    }
}

enum SpliceOutcome {
    /// No new commits were added; the cached window topology is unchanged.
    ReuseCached,
    /// Topologically sorted new prefix commits to prepend onto the cached session.
    Prefix(Vec<RawCommitNode>),
}

/// Attempts an incremental `old-tips..new-tips` walk against a cached
/// [`SolvedGraphSession`]. Accepts both single-tip and multi-tip forward
/// updates as well as commits whose parents sit deeper than row 0. Returns
/// `None` on any history rewrite, tip deletion/rewind, or prefix-cap overflow
/// so the caller falls back cleanly to a full walk.
fn try_incremental_splice(
    repo_path: &str,
    cached: &SolvedGraphSession,
    new_tips: &[String],
    max_commits: usize,
    rewrite_stamp_before: Option<u64>,
) -> Option<SpliceOutcome> {
    if rewrite_stamp_before.is_none()
        || cached.metadata.history_rewrite_stamp != rewrite_stamp_before
    {
        return None;
    }
    if new_tips == cached.metadata.tip_ids.as_slice() {
        return Some(SpliceOutcome::ReuseCached);
    }
    let old_tip_set: HashSet<&str> = cached.metadata.tip_ids.iter().map(String::as_str).collect();
    let new_tip_set: HashSet<&str> = new_tips.iter().map(String::as_str).collect();
    let added_tips: Vec<&str> = new_tips
        .iter()
        .map(String::as_str)
        .filter(|t| !old_tip_set.contains(t))
        .collect();
    let removed_tips: Vec<&str> = cached
        .metadata
        .tip_ids
        .iter()
        .map(String::as_str)
        .filter(|t| !new_tip_set.contains(t))
        .collect();

    if added_tips.is_empty() {
        // Tips were only deleted or rewound to existing tips; fall back to
        // a full walk so dropped commits never linger in the window.
        return None;
    }

    let prefix_cap = max_commits.min(SPLICE_PREFIX_CAP);
    let prefix = GitReader::read_commit_history_range(
        repo_path,
        new_tips,
        &cached.metadata.tip_ids,
        prefix_cap.saturating_add(1),
    )
    .ok()?;
    if prefix.len() > prefix_cap {
        return None;
    }
    if prefix.is_empty() {
        // Every added tip was already reachable from `old_tips` (e.g., a new
        // branch or tag pointing at an existing ancestor).
        return removed_tips
            .is_empty()
            .then_some(SpliceOutcome::ReuseCached);
    }

    let prefix_parents: HashSet<&str> = prefix
        .iter()
        .flat_map(|c| c.parent_ids.iter().map(String::as_str))
        .collect();

    // Every removed old tip must be directly reached by `prefix`, proving no
    // tip was deleted, force-pushed away, or rebased.
    if !removed_tips.iter().all(|t| prefix_parents.contains(t)) {
        return None;
    }

    Some(SpliceOutcome::Prefix(prefix))
}

/// [`cmd_get_commit_graph`] on the calling thread, so a test can pin the
/// clock the stamps are judged by.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn commit_graph_page(
    repo_path: String,
    max_commits: usize,
    query: Option<String>,
    revision: Option<String>,
    skip: Option<usize>,
    ref_scope: Option<RefScope>,
    known_token: Option<String>,
    coarsen_mode: Option<CoarsenMode>,
    expanded_span_ids: Option<Vec<String>>,
    viewport_rows: Option<usize>,
) -> Result<CommitGraphPayload, CommandError> {
    commit_graph_page_full(
        repo_path,
        max_commits,
        query,
        revision,
        skip,
        ref_scope,
        known_token,
        coarsen_mode,
        expanded_span_ids,
        None,
        None,
        None,
        None,
        viewport_rows,
    )
}

/// [`cmd_get_commit_graph`] on the calling thread with bounded ref-scope and
/// linear-run collapse options.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn commit_graph_page_with_options(
    repo_path: String,
    max_commits: usize,
    query: Option<String>,
    revision: Option<String>,
    skip: Option<usize>,
    ref_scope: Option<RefScope>,
    known_token: Option<String>,
    max_refs: Option<usize>,
    pinned_refs: Option<Vec<String>>,
    collapse_linear_runs: Option<bool>,
    expanded_runs: Option<Vec<String>>,
) -> Result<CommitGraphPayload, CommandError> {
    commit_graph_page_full(
        repo_path,
        max_commits,
        query,
        revision,
        skip,
        ref_scope,
        known_token,
        None,
        None,
        max_refs,
        pinned_refs,
        collapse_linear_runs,
        expanded_runs,
        None,
    )
}

/// Full [`cmd_get_commit_graph`] execution on the calling thread with coarsening,
/// bounded ref-scope, linear-run collapse, and viewport windowing options.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn commit_graph_page_full(
    repo_path: String,
    max_commits: usize,
    query: Option<String>,
    revision: Option<String>,
    skip: Option<usize>,
    ref_scope: Option<RefScope>,
    known_token: Option<String>,
    coarsen_mode: Option<CoarsenMode>,
    expanded_span_ids: Option<Vec<String>>,
    max_refs: Option<usize>,
    pinned_refs: Option<Vec<String>>,
    collapse_linear_runs: Option<bool>,
    expanded_runs: Option<Vec<String>>,
    viewport_rows: Option<usize>,
) -> Result<CommitGraphPayload, CommandError> {
    commit_graph_page_full_wire(
        repo_path,
        max_commits,
        query,
        revision,
        skip,
        ref_scope,
        known_token,
        coarsen_mode,
        expanded_span_ids,
        max_refs,
        pinned_refs,
        collapse_linear_runs,
        expanded_runs,
        viewport_rows,
        None,
        None,
        None,
    )
    .map(CommitGraphWirePayload::into_payload)
}

/// The first page in a chosen commit order and lane layout, on the calling
/// thread.
#[cfg(test)]
pub(super) fn commit_graph_page_arranged(
    repo_path: &str,
    max_commits: usize,
    revision: Option<&str>,
    known_token: Option<&str>,
    graph_order: Option<GraphOrder>,
    lane_layout: Option<LaneLayout>,
) -> Result<CommitGraphPayload, CommandError> {
    commit_graph_page_full_wire(
        repo_path.to_string(),
        max_commits,
        None,
        revision.map(str::to_string),
        None,
        None,
        known_token.map(str::to_string),
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        graph_order,
        lane_layout,
        None,
    )
    .map(CommitGraphWirePayload::into_payload)
}

/// The first page with explicit provisional ordering opt-in, on the calling
/// thread (for integration tests and benchmarks).
#[cfg(test)]
pub(super) fn commit_graph_page_provisional(
    repo_path: &str,
    max_commits: usize,
    viewport_rows: Option<usize>,
    allow_provisional: bool,
) -> Result<CommitGraphPayload, CommandError> {
    commit_graph_page_full_wire(
        repo_path.to_string(),
        max_commits,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        viewport_rows,
        None,
        None,
        Some(allow_provisional),
    )
    .map(CommitGraphWirePayload::into_payload)
}

/// Zero-spawn commit-graph state inspection for choosing between fast Phase 1
/// provisional date-order walks and direct single-phase `--topo-order` walks.
fn inspect_commit_graph_state(repo_path: &str) -> CommitGraphState {
    let repo = Path::new(repo_path);
    let Ok((private, common)) = crate::repository_trust::git_directories(repo) else {
        return CommitGraphState::Unknown;
    };
    crate::storage::commit_graph::inspect(repo, &private, &common).state
}

/// Says that the mainline is not on a page asked to lead with it: the walk
/// takes the newest commits, so a mainline older than all of them is not there
/// to be moved up. `None` when a tip is drawn, when none is known, and when
/// loading more would not help.
fn mainline_outside_window_notice(
    window: &[RawCommitNode],
    has_more: bool,
    mainline: &ResolvedMainline,
) -> Option<String> {
    let (_, name) = mainline.tips.first()?;
    if !has_more {
        return None;
    }
    let tips: HashSet<&str> = mainline.tips.iter().map(|(id, _)| id.as_str()).collect();
    (!window
        .iter()
        .any(|commit| tips.contains(commit.id.as_str())))
    .then(|| format!("{name} is outside the loaded window; load more to reach it."))
}

#[allow(clippy::too_many_arguments)]
fn commit_graph_page_full_wire(
    repo_path: String,
    max_commits: usize,
    query: Option<String>,
    revision: Option<String>,
    skip: Option<usize>,
    ref_scope: Option<RefScope>,
    known_token: Option<String>,
    coarsen_mode: Option<CoarsenMode>,
    expanded_span_ids: Option<Vec<String>>,
    max_refs: Option<usize>,
    pinned_refs: Option<Vec<String>>,
    collapse_linear_runs: Option<bool>,
    expanded_runs: Option<Vec<String>>,
    viewport_rows: Option<usize>,
    graph_order: Option<GraphOrder>,
    lane_layout: Option<LaneLayout>,
    allow_provisional: Option<bool>,
) -> Result<CommitGraphWirePayload, CommandError> {
    {
        // Absent, or from a client built before the field existed: the named
        // set. A MALFORMED value never reaches here — serde refuses the whole
        // argument struct, which is the right answer at an IPC boundary and is
        // why the frontend normalizes the persisted preference before sending
        // it. Widening the graph beyond the refs it can label stays opt-in.
        let ref_scope = ref_scope.unwrap_or_default();
        let coarsen_mode = coarsen_mode.unwrap_or_default();
        let expanded_span_ids = expanded_span_ids.unwrap_or_default();
        let coarsen_options = CoarsenOptions {
            mode: coarsen_mode,
            threshold: DEFAULT_COARSEN_THRESHOLD,
            expanded_span_ids: expanded_span_ids.clone(),
            ..CoarsenOptions::default()
        };
        let bounds = crate::graph::RefScopeBounds::from_ipc(max_refs, pinned_refs);
        let collapse_opts =
            crate::graph::LinearRunCollapseOptions::from_ipc(collapse_linear_runs, expanded_runs);
        // Two lists, not one: see [`GraphNotes`]. `warnings` is what someone
        // has to fix; `notices` is what this graph is honestly not drawing.
        let mut notes = GraphNotes::default();
        // Parsing is pure string work, so it happens BEFORE the walk: a `path:`
        // token has to reach git itself. Narrowing a full walk afterwards left
        // every survivor naming parents that had been filtered out, and the
        // lane solver drew the result as disconnected stubs; git's own
        // path-limited log rewrites those parents to the nearest surviving
        // ancestors and keeps the history connected.
        let filter = query
            .as_deref()
            .map(CommitFilter::parse)
            .unwrap_or_default();
        filter.validate().map_err(CommandError::from)?;
        let mut walk_filter = crate::engine::HistoryWalkFilter::from_commit_filter(&filter);
        let post_filter = filter.for_post_filter();
        // A token is only vouched for on the plain first page of a view: a
        // named revision may start anywhere in the ref store, and a paged read
        // is a different window. The stamp is read BEFORE anything is walked,
        // so a ref that moves during this load makes the token it issues stale
        // on arrival instead of naming a state newer than the rows.
        let tokenable = revision.is_none() && skip.unwrap_or(0) == 0;
        // Mainline-first moves the tips up within the first page of the whole
        // repository. One branch's history has nothing to move, and a later
        // page has no tips to lead with, so both keep the topological order.
        let graph_order = match graph_order.unwrap_or_default() {
            GraphOrder::MainlineFirst if !tokenable => GraphOrder::Topo,
            order => order,
        };
        // Zero-spawn commit-graph check: when the caller opts into two-phase
        // loading on an unfiltered first page in default Topo order and the
        // repository lacks a fresh commit-graph covering HEAD, run a fast
        // Phase 1 date-ordered viewport walk (omitting `--topo-order`) so the
        // first rows render immediately while Phase 2 refines in the background.
        let provisional_eligible = allow_provisional == Some(true)
            && graph_order == GraphOrder::Topo
            && tokenable
            && filter.is_empty();
        let detected_cg_state =
            provisional_eligible.then(|| inspect_commit_graph_state(&repo_path));
        let is_provisional = matches!(
            detected_cg_state,
            Some(CommitGraphState::Missing | CommitGraphState::Stale | CommitGraphState::Unknown)
        );
        // One row over the cap: the extra row is the has_more probe and is
        // dropped before lanes are solved. Phase 1 sizes the walk to the
        // initial viewport so Git streams the first screenful immediately.
        let effective_max_commits = if is_provisional {
            viewport_rows
                .unwrap_or(DEFAULT_VIEWPORT_SLICE_ROWS)
                .max(1)
                .min(max_commits.max(1))
        } else {
            max_commits
        };
        let fetch_limit = graph_fetch_limit(effective_max_commits);
        walk_filter.order = graph_order;
        walk_filter.omit_topo_order = is_provisional;
        // History is the long pole; HEAD and ref decorations are independent of
        // it, so they run concurrently instead of serializing three walks behind
        // one another on a large repository.
        // A named-scope walk deliberately leaves some refs out. Probing what
        // it left out only makes sense when the scope is what chose the tips:
        // an explicit `revision` already narrows the walk on the caller's
        // orders, and RefScope::All leaves nothing out to report.
        //
        // Paging and provisional Phase 1 walks are excluded too: Phase 2 probes
        // hidden history when refining to the full `--topo-order` window so the
        // probe never delays the first viewport rows.
        let probe_hidden = !is_provisional
            && revision.is_none()
            && ref_scope == RefScope::Named
            && skip.unwrap_or(0) == 0;
        let lane_layout = lane_layout.unwrap_or_default();
        let issued = issue_seconds();
        let stamp_before = if tokenable && !is_provisional {
            graph_stamp(&repo_path, ref_scope)
        } else {
            None
        };
        let view = view_key_with_options(
            &repo_path,
            effective_max_commits,
            query.as_deref(),
            ref_scope,
            coarsen_mode,
            &expanded_span_ids,
            &bounds,
            &collapse_opts,
            graph_order,
            lane_layout,
            is_provisional,
        );
        let mut cached_session = if tokenable && !is_provisional && filter.is_empty() {
            known_token
                .as_deref()
                .filter(|known| {
                    split_token(known)
                        .is_some_and(|parts| parts.view == hex(view) && token_fresh(parts.issued))
                })
                .and_then(|known| {
                    global_graph_cache()
                        .lock()
                        .ok()
                        .and_then(|mut cache| cache.touch_by_token(&repo_path, view, known))
                })
        } else {
            None
        };
        let rewrite_stamp_before = if tokenable && !is_provisional && filter.is_empty() {
            crate::engine::ref_cache::history_rewrite_fingerprint(Path::new(&repo_path))
        } else {
            None
        };
        // Splicing puts the new commits on top of the page held, which is only
        // where the topological order would list them, and keeps its lanes, which
        // a layout that follows HEAD and the refs may not.
        let spliceable_view = !is_provisional
            && graph_order == GraphOrder::Topo
            && lane_layout == LaneLayout::Compact;
        let can_try_splice = spliceable_view
            && cached_session.as_ref().is_some_and(|cached| {
                rewrite_stamp_before.is_some()
                    && cached.metadata.history_rewrite_stamp == rewrite_stamp_before
            });
        // The probes run before the walk when a token can still hold
        // (`unchanged` fast path) OR when a fresh cached window is eligible
        // for incremental `old-tips..new-tips` splicing. Any other request,
        // including one whose token is stale/unknown, starts the full walk at
        // once beside the probes.
        let probe_first = !is_provisional
            && (known_token
                .as_deref()
                .zip(stamp_before)
                .is_some_and(|(known, stamp)| token_may_hold(known, view, stamp))
                || can_try_splice);
        // When bounded ref-scope mode may apply (`RefScope::Named`, no explicit
        // revision, not explicitly Unlimited), resolve the bounded decoration
        // listing before launching the history walk so walk set and decoration
        // set are derived from ONE resolved ref list. For provisional Phase 1
        // walks we overlap the fast date-ordered walk with ref decorations so
        // probes never serialize ahead of the first viewport rows.
        let may_bound_refs = !is_provisional
            && revision.is_none()
            && ref_scope == RefScope::Named
            && bounds.max_refs != Some(0);
        // A test's governor injection is thread-local, so the helper that walks
        // history takes the command's, as `off_thread` does for the pool thread.
        #[cfg(test)]
        let injected = crate::sysload::injected_governor_input();
        // The request's cancel flag is thread-local and does not follow a
        // spawn, so the walk puts it in force on whichever thread runs it.
        let walk_cancel = crate::engine::process::read_cancel::current();
        let run_walk = |walk_refs: Option<&[String]>| {
            record_full_history_walk(&repo_path);
            #[cfg(test)]
            let _carried = injected.clone().map(crate::sysload::inject_governor);
            let _cancellable = crate::engine::process::read_cancel::enter(walk_cancel.as_ref());
            GitReader::read_commit_history_paged_with_refs(
                &repo_path,
                skip.unwrap_or(0),
                fetch_limit,
                revision.as_deref(),
                &walk_filter,
                ref_scope,
                walk_refs,
            )
        };
        let (history, head, refs, default_branch, hidden) = std::thread::scope(|scope| {
            let overlap_walk = !probe_first && !may_bound_refs;
            let mut history = overlap_walk.then(|| scope.spawn(|| run_walk(None)));
            let repo2 = repo_path.clone();
            let head = scope.spawn(move || GitReader::head_id(&repo2));
            let repo4 = repo_path.clone();
            let default_branch_handle = scope.spawn(move || GitReader::default_branch_name(&repo4));
            let repo5 = repo_path.clone();
            let hidden = scope.spawn(move || {
                probe_hidden
                    .then(|| crate::graph::probe_hidden_history(&repo5))
                    .transpose()
            });
            let (default_branch, refs) = if may_bound_refs {
                let default_branch = default_branch_handle.join();
                let default_branch_hint = match &default_branch {
                    Ok(Ok(name)) => name.as_deref(),
                    _ => None,
                };
                let refs_result = crate::graph::list_ref_decorations_with_bounds(
                    &repo_path,
                    ref_scope,
                    &bounds,
                    default_branch_hint,
                );
                // Start the history walk as soon as bounded ref resolution
                // finishes (when not waiting for token/splice short-circuit),
                // overlapping it with `probe_hidden_history` instead of
                // serializing behind the hidden probe.
                if !probe_first && history.is_none() {
                    let walk_refs_owned = refs_result
                        .as_ref()
                        .ok()
                        .and_then(|listing| listing.walk_refs.clone());
                    let run_walk_ref = &run_walk;
                    history = Some(scope.spawn(move || run_walk_ref(walk_refs_owned.as_deref())));
                }
                (default_branch, Ok(refs_result))
            } else {
                let repo3 = repo_path.clone();
                let bounds_ref = &bounds;
                let refs = scope.spawn(move || {
                    crate::graph::list_ref_decorations_with_bounds(
                        &repo3, ref_scope, bounds_ref, None,
                    )
                });
                (default_branch_handle.join(), refs.join())
            };
            (
                history.map(|walk| walk.join()),
                head.join(),
                refs,
                default_branch,
                hidden.join(),
            )
        });
        // A failed HEAD or decoration probe degrades exactly one facet of an
        // otherwise-good payload; record it instead of rendering a fallback
        // indistinguishable from an honest empty set (ai's warnings pattern).
        let head_id = match head {
            Ok(Ok(id)) => Some(id),
            Ok(Err(err)) => {
                if head_is_unborn(Path::new(&repo_path), err.message()) {
                    notes.notices.push(UNBORN_HEAD_NOTICE.into());
                } else {
                    notes.warnings.push(format!(
                        "HEAD unavailable ({err}); commit graph may lack the HEAD marker",
                        err = err.message()
                    ));
                }
                None
            }
            Err(_) => {
                notes.warnings.push(
                    "background task failed (thread panic): HEAD probe died; commit graph may \
                     lack the HEAD marker"
                        .into(),
                );
                None
            }
        };
        let (refs, walk_refs, tips_complete) = match refs {
            Ok(Ok(listing)) => {
                let complete = listing.tags_dropped == 0
                    && listing.other_dropped == 0
                    && listing.branches_excluded == 0
                    && listing.remotes_excluded == 0;
                // A capped label set must not pass for a complete one: the
                // rows are still drawn, so silence here would leave a chip
                // missing with nothing to explain it. A notice rather than a
                // warning — the listing succeeded and the cap is ours, so
                // there is nothing here for anyone to fix.
                if let Some(note) = listing.bounded_ref_notice() {
                    notes.notices.push(note);
                }
                if let Some(note) = listing.truncation_warning() {
                    notes.notices.push(note);
                }
                (listing.decorations, listing.walk_refs, complete)
            }
            Ok(Err(err)) => {
                notes.warnings.push(format!(
                    "ref decorations unavailable ({err}); branches/tags will not be labeled",
                    err = err.message()
                ));
                (Vec::new(), None, false)
            }
            Err(_) => {
                notes.warnings.push(
                    "background task failed (thread panic): ref decoration walk died; \
                     branches/tags will not be labeled"
                        .into(),
                );
                (Vec::new(), None, false)
            }
        };
        // The default-branch probe only picks WHICH branch is kept straight;
        // losing it degrades to the conventional names, then HEAD — recorded
        // so a mainline anchored on the wrong branch is never a silent guess.
        let default_branch = match default_branch {
            Ok(Ok(name)) => name,
            Ok(Err(err)) => {
                notes.warnings.push(format!(
                    "default branch unresolved ({err}); the straight mainline column is \
                     anchored on a conventional branch name or HEAD",
                    err = err.message()
                ));
                None
            }
            Err(_) => {
                notes.warnings.push(
                    "background task failed (thread panic): default branch probe died; the \
                     straight mainline column is anchored on a conventional branch name or HEAD"
                        .into(),
                );
                None
            }
        };

        // History outside the walked scope is data, not an error: it is named
        // so the reader can tell "GitPulse is not drawing this" apart from
        // "this does not exist" — the same reason a dangling edge draws a stub
        // instead of a line to whatever sits on the next row.
        match hidden {
            Ok(Ok(Some(hidden))) => {
                if let Some(note) = crate::graph::hidden_ref_warning(&hidden) {
                    notes.notices.push(note);
                }
            }
            Ok(Ok(None)) => {}
            Ok(Err(err)) => notes.warnings.push(format!(
                "hidden-ref probe failed ({err}); refs outside branches, remotes and tags may \
                 hold history this graph does not draw",
                err = err.message()
            )),
            Err(_) => notes.warnings.push(
                "background task failed (thread panic): hidden-ref probe died; refs outside \
                 branches, remotes and tags may hold history this graph does not draw"
                    .into(),
            ),
        }

        // What this page is a function of, as it stands now. Compared with the
        // client's token before any history is read, and issued with the page
        // otherwise.
        let current = tokenable
            .then(|| {
                let stamp = stamp_before?;
                let content =
                    content_key(head_id.as_deref(), &refs, default_branch.as_deref(), &notes)?;
                Some((stamp, content))
            })
            .flatten();
        if let (Some(known), Some((stamp, content))) = (known_token.as_deref(), current) {
            if token_names(known, view, stamp, content) {
                let cached_meta = viewport_rows.and_then(|_| {
                    global_graph_cache()
                        .lock()
                        .ok()
                        .and_then(|mut cache| cache.touch_by_token(&repo_path, view, known))
                });
                return Ok(CommitGraphWirePayload::Sparse(SolvedCommitGraphPayload {
                    graph: SolvedGraph::default(),
                    head_id,
                    refs: Vec::new(),
                    has_more: false,
                    warnings: notes.warnings,
                    notices: notes.notices,
                    mainline_id: None,
                    mainline_name: None,
                    // The token it came with, so its age keeps counting from
                    // the load that really read the page.
                    graph_token: Some(known.to_string()),
                    unchanged: true,
                    window_unchanged: false,
                    handle: cached_meta.as_ref().map(|s| s.handle.clone()),
                    total_rows: cached_meta.as_ref().map(|s| s.len()),
                    max_lane: cached_meta.as_ref().map(|s| s.max_lane),
                    provisional: false,
                    commit_graph_state: None,
                }));
            }
        }

        let tip_ids = if tokenable && filter.is_empty() && tips_complete {
            Some(collect_tip_ids(&refs, head_id.as_deref()))
        } else {
            None
        };
        let resolved_mainline =
            resolve_mainline_hint(&refs, default_branch.as_deref(), head_id.as_deref());
        let current_mainline_sig =
            mainline_signature(&refs, default_branch.as_deref(), head_id.as_deref());
        let current_pinned_digest =
            pinned_ref_boundary_digest(&refs, head_id.as_deref(), &resolved_mainline.hint);

        // Try the incremental `old-tips..new-tips` splice against the unified
        // `SolvedGraphSession` before falling back to the full history walk.
        let splice_outcome = if spliceable_view && history.is_none() && notes.warnings.is_empty() {
            match (cached_session.as_deref(), tip_ids.as_deref()) {
                (Some(cached), Some(new_tips)) => try_incremental_splice(
                    &repo_path,
                    cached,
                    new_tips,
                    max_commits,
                    rewrite_stamp_before,
                ),
                _ => None,
            }
        } else {
            None
        };

        // Fast path 1: no new commits were added (ref-only move on either a
        // plain or coarsened/collapsed session whose pinned ref boundaries and
        // mainline anchor are unchanged). Returns `window_unchanged: true`
        // without re-walking history, re-coarsening, or re-solving lanes.
        if matches!(splice_outcome, Some(SpliceOutcome::ReuseCached)) {
            if let (Some(known), Some(cached)) = (known_token.as_deref(), cached_session.as_deref())
            {
                let topology_unchanged = cached.metadata.mainline_signature == current_mainline_sig
                    && (!cached.metadata.is_coarsened_or_collapsed
                        || cached.metadata.pinned_ref_digest == Some(current_pinned_digest));
                if tokenable
                    && notes.warnings.is_empty()
                    && cached.metadata.window_hash != 0
                    && topology_unchanged
                    && token_names_window(known, view, cached.metadata.window_hash)
                {
                    let token = match current {
                        Some((stamp, content))
                            if stamp_before.is_some()
                                && graph_stamp(&repo_path, ref_scope) == stamp_before =>
                        {
                            Some(issued_token(
                                view,
                                stamp,
                                content,
                                cached.metadata.window_hash,
                                issued,
                            ))
                        }
                        _ => None,
                    };
                    let cached_notices = cached.metadata.assembly_notices.clone();
                    // Drop our local Arc before touching the cache so
                    // `Arc::get_mut` can refresh `tip_ids` in place.
                    drop(cached_session);
                    let handle = global_graph_cache().lock().ok().and_then(|mut cache| {
                        cache.update_token_and_tips_for_view(
                            &repo_path,
                            view,
                            known,
                            token.clone(),
                            tip_ids.clone(),
                        )
                    });
                    notes.notices.extend(cached_notices);
                    return Ok(CommitGraphWirePayload::Sparse(SolvedCommitGraphPayload {
                        graph: SolvedGraph::default(),
                        head_id,
                        refs,
                        has_more: false,
                        warnings: notes.warnings,
                        notices: notes.notices,
                        mainline_id: None,
                        mainline_name: None,
                        graph_token: token,
                        unchanged: false,
                        window_unchanged: true,
                        handle: viewport_rows.and(handle),
                        total_rows: None,
                        max_lane: None,
                        provisional: false,
                        commit_graph_state: None,
                    }));
                }
            }
        }

        // Fast path 2: incremental prefix-only re-solve on a unified
        // `SolvedGraphSession` (both uncoarsened and coarsened/linear-collapsed
        // sessions). Solves only `prefix` + bounded boundary/convergence zone
        // and shifts `span_edges`/`max_target_prefix` in place; falls back
        // cleanly to a full walk / `LaneSolver::solve_with_row_hints` pass if
        // convergence fails, boundary buffers are exceeded, or the mainline
        // anchor changes.
        let mut fallback_spliced_raw: Option<Vec<RawCommitNode>> = None;
        if let Some(SpliceOutcome::Prefix(prefix)) = splice_outcome {
            if let Some(cached) = cached_session.take() {
                let old_raw_len = cached
                    .metadata
                    .condensation
                    .as_ref()
                    .map_or(cached.len(), |c| c.raw_len);
                let effective_after = prefix.len().saturating_add(old_raw_len).min(max_commits);
                let coarsen_after = coarsen_options.should_activate(effective_after);
                let collapse_after = collapse_opts.should_collapse(effective_after);

                if cached.metadata.is_coarsened_or_collapsed && (coarsen_after || collapse_after) {
                    let old_handle = cached.handle.clone();
                    // Remove from global cache before `try_splice_condensed_session`
                    // so `Arc::try_unwrap` moves suffix blocks without cloning.
                    let removed_from_cache = global_graph_cache()
                        .lock()
                        .ok()
                        .and_then(|mut cache| cache.remove_by_handle(&old_handle));
                    drop(removed_from_cache);

                    match crate::graph::try_splice_condensed_session(
                        cached,
                        next_session_handle(),
                        SessionKey {
                            repo_path: repo_path.clone(),
                            view_key: view,
                            graph_token: None,
                        },
                        &prefix,
                        max_commits,
                        &refs,
                        head_id.as_deref(),
                        &resolved_mainline.hint,
                        current_mainline_sig,
                        |id| resolved_mainline.name_for(id, &refs),
                        Some(current_pinned_digest),
                        tip_ids.clone().unwrap_or_default(),
                        rewrite_stamp_before,
                        &coarsen_options,
                        &collapse_opts,
                        12,
                    ) {
                        Ok(mut updated_session) => {
                            let settled = tokenable
                                && stamp_before.is_some()
                                && graph_stamp(&repo_path, ref_scope) == stamp_before;
                            let rewrite_settled = rewrite_stamp_before.is_some()
                                && crate::engine::ref_cache::history_rewrite_fingerprint(
                                    Path::new(&repo_path),
                                ) == rewrite_stamp_before;
                            let window_hash = window_key_from_session(
                                &updated_session,
                                &refs,
                                default_branch.as_deref(),
                                head_id.as_deref(),
                            );
                            let graph_token = if settled {
                                current.map(|(stamp, content)| {
                                    issued_token(view, stamp, content, window_hash, issued)
                                })
                            } else {
                                None
                            };
                            updated_session.metadata.window_hash = window_hash;
                            if !rewrite_settled {
                                updated_session.metadata.history_rewrite_stamp = None;
                            }
                            updated_session.key.graph_token = graph_token.clone();

                            let new_has_more = updated_session.metadata.has_more;
                            let new_mainline_id = updated_session.metadata.mainline_id.clone();
                            let new_mainline_name = updated_session.metadata.mainline_name.clone();
                            notes
                                .notices
                                .extend(updated_session.metadata.assembly_notices.clone());

                            let total_rows = updated_session.len();
                            let max_lane = updated_session.max_lane;
                            let session = if let Ok(mut cache) = global_graph_cache().lock() {
                                cache.insert_session(updated_session)
                            } else {
                                Arc::new(updated_session)
                            };

                            if let Some(viewport_count) = viewport_rows {
                                let initial = session.slice(0, viewport_count.max(1));
                                return Ok(CommitGraphWirePayload::Dense(CommitGraphPayload {
                                    rows: initial.rows,
                                    head_id,
                                    refs,
                                    has_more: new_has_more,
                                    warnings: notes.warnings,
                                    notices: notes.notices,
                                    mainline_id: new_mainline_id,
                                    mainline_name: new_mainline_name,
                                    graph_token,
                                    unchanged: false,
                                    window_unchanged: false,
                                    handle: Some(session.handle.clone()),
                                    total_rows: Some(total_rows),
                                    max_lane: Some(max_lane),
                                    provisional: false,
                                    commit_graph_state: None,
                                }));
                            }
                            return Ok(CommitGraphWirePayload::Sparse(SolvedCommitGraphPayload {
                                graph: session.to_solved_graph(),
                                head_id,
                                refs,
                                has_more: new_has_more,
                                warnings: notes.warnings,
                                notices: notes.notices,
                                mainline_id: new_mainline_id,
                                mainline_name: new_mainline_name,
                                graph_token,
                                unchanged: false,
                                window_unchanged: false,
                                handle: None,
                                total_rows: None,
                                max_lane: None,
                                provisional: false,
                                commit_graph_state: None,
                            }));
                        }
                        Err(prior_back) => {
                            // Boundary re-condensation could not prove a clean cut
                            // within bounded buffers: leave `fallback_spliced_raw`
                            // as `None` so we run a full history walk + assembly,
                            // while keeping `prior_back` for lane continuity hints.
                            cached_session = Some(prior_back);
                        }
                    }
                } else if !cached.metadata.is_coarsened_or_collapsed {
                    let prefix_solved = if !coarsen_after && !collapse_after {
                        LaneSolver::new(12).solve_incremental_prefix_session(
                            &prefix,
                            &cached,
                            max_commits,
                            &resolved_mainline.hint,
                            cached.metadata.mainline_id.as_deref(),
                            cached.metadata.frontier.as_ref(),
                        )
                    } else {
                        None
                    };

                    if let Some(solved) = prefix_solved {
                        let old_handle = cached.handle.clone();
                        let new_has_more = prefix.len().saturating_add(cached.len()) > max_commits
                            || cached.metadata.has_more;
                        let new_probe_tail =
                            if prefix.len().saturating_add(cached.len()) > max_commits {
                                let probe_old_idx = max_commits.saturating_sub(prefix.len());
                                cached.row(probe_old_idx).map(raw_from_solved_row)
                            } else {
                                cached.metadata.probe_tail.clone()
                            };
                        let new_mainline_id = solved
                            .prefix_rows
                            .iter()
                            .find(|r| r.is_mainline)
                            .map(|r| r.id.clone())
                            .or_else(|| cached.metadata.mainline_id.clone());
                        let new_mainline_name = new_mainline_id
                            .as_deref()
                            .and_then(|id| resolved_mainline.name_for(id, &refs));

                        // Remove from global cache before `apply_incremental_prefix`
                        // so `Arc::try_unwrap` moves suffix rows without cloning.
                        let removed_from_cache = global_graph_cache()
                            .lock()
                            .ok()
                            .and_then(|mut cache| cache.remove_by_handle(&old_handle));
                        drop(removed_from_cache);

                        let new_metadata = SessionMetadata {
                            tip_ids: tip_ids.clone().unwrap_or_default(),
                            history_rewrite_stamp: rewrite_stamp_before,
                            mainline_id: new_mainline_id.clone(),
                            mainline_name: new_mainline_name.clone(),
                            mainline_signature: current_mainline_sig,
                            has_more: new_has_more,
                            probe_tail: new_probe_tail,
                            pinned_ref_digest: None,
                            is_coarsened_or_collapsed: false,
                            assembly_notices: Vec::new(),
                            window_hash: 0,
                            frontier: Some(solved.frontier),
                            condensation: None,
                        };

                        match SolvedGraphSession::apply_incremental_prefix(
                            cached,
                            next_session_handle(),
                            SessionKey {
                                repo_path: repo_path.clone(),
                                view_key: view,
                                graph_token: None,
                            },
                            solved,
                            new_metadata,
                        ) {
                            Ok(mut updated_session) => {
                                let settled = tokenable
                                    && stamp_before.is_some()
                                    && graph_stamp(&repo_path, ref_scope) == stamp_before;
                                let rewrite_settled = rewrite_stamp_before.is_some()
                                    && crate::engine::ref_cache::history_rewrite_fingerprint(
                                        Path::new(&repo_path),
                                    ) == rewrite_stamp_before;
                                let window_hash = window_key_from_session(
                                    &updated_session,
                                    &refs,
                                    default_branch.as_deref(),
                                    head_id.as_deref(),
                                );
                                let graph_token = if settled {
                                    current.map(|(stamp, content)| {
                                        issued_token(view, stamp, content, window_hash, issued)
                                    })
                                } else {
                                    None
                                };
                                updated_session.metadata.window_hash = window_hash;
                                if !rewrite_settled {
                                    updated_session.metadata.history_rewrite_stamp = None;
                                }
                                updated_session.key.graph_token = graph_token.clone();

                                let total_rows = updated_session.len();
                                let max_lane = updated_session.max_lane;
                                let session = if let Ok(mut cache) = global_graph_cache().lock() {
                                    cache.insert_session(updated_session)
                                } else {
                                    Arc::new(updated_session)
                                };

                                if let Some(viewport_count) = viewport_rows {
                                    let initial = session.slice(0, viewport_count.max(1));
                                    return Ok(CommitGraphWirePayload::Dense(CommitGraphPayload {
                                        rows: initial.rows,
                                        head_id,
                                        refs,
                                        has_more: new_has_more,
                                        warnings: notes.warnings,
                                        notices: notes.notices,
                                        mainline_id: new_mainline_id,
                                        mainline_name: new_mainline_name,
                                        graph_token,
                                        unchanged: false,
                                        window_unchanged: false,
                                        handle: Some(session.handle.clone()),
                                        total_rows: Some(total_rows),
                                        max_lane: Some(max_lane),
                                        provisional: false,
                                        commit_graph_state: None,
                                    }));
                                }
                                return Ok(CommitGraphWirePayload::Sparse(
                                    SolvedCommitGraphPayload {
                                        graph: session.to_solved_graph(),
                                        head_id,
                                        refs,
                                        has_more: new_has_more,
                                        warnings: notes.warnings,
                                        notices: notes.notices,
                                        mainline_id: new_mainline_id,
                                        mainline_name: new_mainline_name,
                                        graph_token,
                                        unchanged: false,
                                        window_unchanged: false,
                                        handle: None,
                                        total_rows: None,
                                        max_lane: None,
                                        provisional: false,
                                        commit_graph_state: None,
                                    },
                                ));
                            }
                            Err(prior_back) => {
                                // Tail-truncation dangling-tail conflict: reconstruct
                                // raw commits from `prefix ++ prior_back.rows` and
                                // fall back to full `solve_with_row_hints`.
                                let mut spliced = Vec::with_capacity(
                                    prefix
                                        .len()
                                        .saturating_add(prior_back.len())
                                        .saturating_add(1)
                                        .min(fetch_limit),
                                );
                                spliced.extend(prefix);
                                let remaining = fetch_limit.saturating_sub(spliced.len());
                                spliced.extend(
                                    prior_back
                                        .iter_rows()
                                        .take(remaining)
                                        .map(raw_from_solved_row),
                                );
                                if spliced.len() < fetch_limit {
                                    if let Some(probe) = prior_back.metadata.probe_tail.as_ref() {
                                        spliced.push(probe.clone());
                                    }
                                }
                                fallback_spliced_raw = Some(spliced);
                                cached_session = Some(prior_back);
                            }
                        }
                    } else {
                        // Convergence budget exceeded, mainline anchor shifted, or
                        // coarsening/collapse activated: reconstruct raw commits
                        // from `prefix ++ cached.rows` without re-running git log
                        // and fall back to full `solve_with_row_hints`.
                        let mut spliced = Vec::with_capacity(
                            prefix
                                .len()
                                .saturating_add(cached.len())
                                .saturating_add(1)
                                .min(fetch_limit),
                        );
                        spliced.extend(prefix);
                        let remaining = fetch_limit.saturating_sub(spliced.len());
                        spliced.extend(cached.iter_rows().take(remaining).map(raw_from_solved_row));
                        if spliced.len() < fetch_limit {
                            if let Some(probe) = cached.metadata.probe_tail.as_ref() {
                                spliced.push(probe.clone());
                            }
                        }
                        fallback_spliced_raw = Some(spliced);
                        cached_session = Some(cached);
                    }
                } else {
                    // Condensation state changed (e.g. condensed -> uncondensed):
                    // fall back to full walk.
                    cached_session = Some(cached);
                }
            }
        }

        // The walk runs on its own thread; a refusal there comes back in its
        // error with its kind, so a deferred history read is typed (and
        // retried) as it is when the walk runs inline.
        let mut raw_commits = match fallback_spliced_raw {
            Some(raw) => raw,
            None => {
                let history = match history {
                    Some(history) => history,
                    None => std::thread::scope(|scope| {
                        let walk_refs_ref = walk_refs.as_deref();
                        scope.spawn(move || run_walk(walk_refs_ref)).join()
                    }),
                };
                let history = match history {
                    Ok(history) => history,
                    Err(_) => Err("history walker panicked".into()),
                };
                history?
            }
        };
        if graph_order == GraphOrder::MainlineFirst {
            // The has_more probe is the row the walk stopped at: it stays last,
            // so it is the row dropped before lanes are solved.
            let probe = raw_commits.split_off(raw_commits.len().min(effective_max_commits));
            if filter.is_empty() {
                notes.notices.extend(mainline_outside_window_notice(
                    &raw_commits,
                    !probe.is_empty(),
                    &resolved_mainline,
                ));
            }
            raw_commits = reorder_mainline_first(raw_commits, &resolved_mainline.hint);
            raw_commits.extend(probe);
        } else if is_provisional || graph_order == GraphOrder::Date {
            // Date-ordered walks can invert a parent above its child under
            // committer clock skew. Sort in-window topologically before
            // LaneSolver while keeping the has_more probe row at the end.
            let probe = raw_commits.split_off(raw_commits.len().min(effective_max_commits));
            raw_commits = topo_sort_in_window(raw_commits);
            raw_commits.extend(probe);
        }
        if is_provisional {
            let provisional_notice = match detected_cg_state {
                Some(CommitGraphState::Missing) => {
                    "Showing fast date-ordered history while topological order loads \
                     (no commit-graph file found)."
                }
                Some(CommitGraphState::Stale) => {
                    "Showing fast date-ordered history while topological order loads \
                     (commit-graph is stale)."
                }
                _ => "Showing fast date-ordered history while topological order loads.",
            };
            notes.notices.push(provisional_notice.to_string());
        }
        // What the walk returned, before any lane is solved. Computed for both
        // plain and coarsened/collapsed unfiltered views: coarsened and
        // collapsed views include `pinned_ref_boundary_digest` so ref-only
        // moves that preserve pinned boundaries return `window_unchanged: true`
        // without re-running `coarsen_history` or `LaneSolver`.
        let effective_rows = raw_commits.len().min(effective_max_commits);
        let may_coarsen = coarsen_options.should_activate(effective_rows);
        let may_collapse = collapse_opts.should_collapse(effective_rows);
        let is_coarsened_or_collapsed = may_coarsen || may_collapse;
        let lane_policy = match lane_layout {
            LaneLayout::Compact => LanePolicy::default(),
            LaneLayout::HeadBesideMain => resolve_lane_policy(&refs, head_id.as_deref()),
        };
        // Under a lane policy the same rows are drawn differently once HEAD or a
        // ref moves, so what the policy reads is part of the window too.
        let pinned_digest = match (is_coarsened_or_collapsed, lane_layout) {
            (coarse, LaneLayout::HeadBesideMain) => Some(hash_of((
                coarse.then_some(current_pinned_digest),
                &lane_policy,
            ))),
            (true, LaneLayout::Compact) => Some(current_pinned_digest),
            (false, LaneLayout::Compact) => None,
        };
        let window = filter.is_empty().then(|| {
            window_key_with_digest(
                &raw_commits,
                &refs,
                default_branch.as_deref(),
                head_id.as_deref(),
                pinned_digest,
            )
        });
        if let (Some(known), Some(window)) = (known_token.as_deref(), window) {
            if tokenable && notes.warnings.is_empty() && token_names_window(known, view, window) {
                // A token for the new state when the stamp has settled, else
                // none. Never the one held: these refs were read after that
                // token's state, so pairing them with it would let a later
                // reload whose fingerprint returned to the old one (a loose
                // ref created then deleted) match it and be answered
                // unchanged while the client still draws the refs of the
                // moved state. The client drops the token it offered when no
                // new one comes back, so the next reload is a full read.
                let token = match current {
                    Some((stamp, content))
                        if stamp_before.is_some()
                            && graph_stamp(&repo_path, ref_scope) == stamp_before =>
                    {
                        Some(issued_token(view, stamp, content, window, issued))
                    }
                    _ => None,
                };
                let cached_notices = cached_session
                    .as_deref()
                    .map(|s| s.metadata.assembly_notices.clone())
                    .unwrap_or_default();
                drop(cached_session);
                let handle = global_graph_cache().lock().ok().and_then(|mut cache| {
                    cache.update_token_and_tips_for_view(
                        &repo_path,
                        view,
                        known,
                        token.clone(),
                        tip_ids.clone(),
                    )
                });
                notes.notices.extend(cached_notices);
                return Ok(CommitGraphWirePayload::Sparse(SolvedCommitGraphPayload {
                    graph: SolvedGraph::default(),
                    head_id,
                    refs,
                    has_more: false,
                    warnings: notes.warnings,
                    notices: notes.notices,
                    mainline_id: None,
                    mainline_name: None,
                    graph_token: token,
                    unchanged: false,
                    window_unchanged: true,
                    handle: viewport_rows.and(handle),
                    total_rows: None,
                    max_lane: None,
                    provisional: false,
                    commit_graph_state: None,
                }));
            }
        }
        let probe_tail = (raw_commits.len() > effective_max_commits)
            .then(|| raw_commits[effective_max_commits].clone());
        let prior_rows: Vec<&SolvedCommitRow> = cached_session
            .as_deref()
            .map(|s| s.iter_rows().collect())
            .unwrap_or_default();
        let (mut payload, frontier, assembly_notices, condensation_info) =
            crate::graph::assemble_commit_graph_full_solved_with_condensation(
                raw_commits,
                effective_max_commits,
                &post_filter,
                refs,
                default_branch.as_deref(),
                head_id,
                notes,
                &prior_rows,
                &coarsen_options,
                &collapse_opts,
                lane_policy,
            );
        payload.provisional = is_provisional;
        payload.commit_graph_state = detected_cg_state;
        // Drop reference to prior session before inserting the replacement.
        drop(cached_session);

        // Vouched for only if no ref, config or history-rewriting file moved
        // while the page was being drawn: the rows were read after the stamp
        // and the decorations in the same window, so an unchanged stamp ties
        // them to one state. Provisional pages never issue a graph_token so
        // they can never mask a refined `--topo-order` page.
        let mut settled_rewrite_stamp = None;
        if tokenable
            && !is_provisional
            && stamp_before.is_some()
            && graph_stamp(&repo_path, ref_scope) == stamp_before
        {
            payload.graph_token = current.map(|(stamp, content)| {
                issued_token(view, stamp, content, window.unwrap_or(0), issued)
            });
            if let Some(rw_stamp) = rewrite_stamp_before {
                if crate::engine::ref_cache::history_rewrite_fingerprint(Path::new(&repo_path))
                    == Some(rw_stamp)
                {
                    settled_rewrite_stamp = Some(rw_stamp);
                }
            }
        }

        let should_cache_session = viewport_rows.is_some()
            || (tokenable
                && filter.is_empty()
                && payload.graph_token.is_some()
                && settled_rewrite_stamp.is_some());
        if should_cache_session {
            let (condensation_state, raw_digest_source) = match condensation_info {
                Some(info) => (
                    Some(info.state),
                    Some((info.raw_commits, info.emit_raw_indices)),
                ),
                None => (None, None),
            };
            let metadata = SessionMetadata {
                tip_ids: tip_ids.unwrap_or_default(),
                history_rewrite_stamp: settled_rewrite_stamp,
                mainline_id: payload.mainline_id.clone(),
                mainline_name: payload.mainline_name.clone(),
                mainline_signature: current_mainline_sig,
                has_more: payload.has_more,
                probe_tail,
                pinned_ref_digest: pinned_digest,
                is_coarsened_or_collapsed,
                assembly_notices,
                window_hash: window.unwrap_or(0),
                frontier: Some(frontier),
                condensation: condensation_state,
            };
            let raw_digest_ref = raw_digest_source
                .as_ref()
                .map(|(raw, emit)| (raw.as_slice(), emit.as_slice()));
            let total_rows = payload.graph.rows.len();
            if let Some(viewport_count) = viewport_rows {
                let slice_count = viewport_count.max(1);
                if let Ok(mut cache) = global_graph_cache().lock() {
                    let full_graph = std::mem::take(&mut payload.graph);
                    let session = cache.insert_session(
                        SolvedGraphSession::from_solved_graph_with_raw_digests(
                            next_session_handle(),
                            SessionKey {
                                repo_path,
                                view_key: view,
                                graph_token: payload.graph_token.clone(),
                            },
                            full_graph,
                            metadata,
                            raw_digest_ref,
                        ),
                    );
                    let initial = session.slice(0, slice_count);
                    let mut dense = payload.into_payload();
                    dense.rows = initial.rows;
                    dense.handle = Some(session.handle.clone());
                    dense.total_rows = Some(total_rows);
                    dense.max_lane = Some(session.max_lane);
                    return Ok(CommitGraphWirePayload::Dense(dense));
                }
            } else if let Ok(mut cache) = global_graph_cache().lock() {
                cache.insert_session(SolvedGraphSession::from_solved_graph_with_raw_digests(
                    next_session_handle(),
                    SessionKey {
                        repo_path,
                        view_key: view,
                        graph_token: payload.graph_token.clone(),
                    },
                    payload.graph.clone(),
                    metadata,
                    raw_digest_ref,
                ));
            }
        }
        Ok(CommitGraphWirePayload::Sparse(payload))
    }
}

/// Rows to request from the history walker for one graph page: the user's cap
/// plus one has_more probe row (dropped before lanes are solved).
pub(super) fn graph_fetch_limit(max_commits: usize) -> usize {
    max_commits.clamp(1, GitReader::MAX_HISTORY_COMMITS) + 1
}

/// Commits the stack's first read takes from the global history. Older forks
/// are found by the repair pass in [`crate::stack::repaired_hierarchy`].
const STACK_HISTORY_WINDOW: usize = 2000;

pub(super) use crate::stack::StackWalkBudget;

/// Resolves the local stack hierarchy for `repo_path` with production walk budgets.
pub(crate) fn stack_hierarchy_for_repo(
    repo_path: &str,
) -> Result<crate::stack::StackHierarchyPayload, CommandError> {
    #[cfg(test)]
    if let Some(deadline) = STACK_DEADLINE.get() {
        let budget = StackWalkBudget {
            deadline,
            ..StackWalkBudget::PRODUCTION
        };
        return stack_hierarchy(repo_path, STACK_HISTORY_WINDOW, budget);
    }
    stack_hierarchy(repo_path, STACK_HISTORY_WINDOW, StackWalkBudget::PRODUCTION)
}

#[cfg(test)]
thread_local! {
    /// Another deadline for [`stack_hierarchy_for_repo`] on this thread.
    pub(crate) static STACK_DEADLINE: std::cell::Cell<Option<std::time::Duration>> =
        const { std::cell::Cell::new(None) };
}

#[tauri::command(async)]
pub async fn cmd_get_stack_hierarchy(
    repo_path: String,
) -> Result<crate::stack::StackHierarchyPayload, IpcError> {
    off_thread(move || stack_hierarchy_for_repo(&repo_path)).await
}

pub(super) fn stack_hierarchy(
    repo_path: &str,
    window: usize,
    budget: StackWalkBudget,
) -> Result<crate::stack::StackHierarchyPayload, CommandError> {
    let branches = GitReader::list_branches(repo_path)?;
    let mut persisted_meta = crate::engine::git_reader::config_snapshot(Path::new(repo_path))
        .map(|cfg| crate::stack::parse_stack_metadata_from_config(&cfg))
        .unwrap_or_default();
    if let Ok(json_meta) = crate::engine::GitWriter::read_stack_metadata(Path::new(repo_path)) {
        persisted_meta.extend(json_meta);
    }

    crate::stack::repaired_hierarchy(repo_path, &branches, &persisted_meta, window, budget)
}

#[cfg(test)]
mod pushdown_tests {
    use super::*;
    use crate::procguard::LockedSpawn;

    fn run_git(dir: &Path, args: &[&str]) {
        let out = crate::test_support::pinned_git_command()
            .current_dir(dir)
            .args(args)
            .output_locked()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn commit_graph_page_full_pushes_author_beyond_max_commits() {
        let dir = tempfile::tempdir().expect("tempdir");
        run_git(dir.path(), &["init", "-q", "-b", "main"]);
        run_git(dir.path(), &["config", "user.name", "Current Dev"]);
        run_git(dir.path(), &["config", "user.email", "current@example.com"]);
        run_git(dir.path(), &["config", "commit.gpgsign", "false"]);

        // 30 commits total; legacy-dev committed at index 5 (depth 25 from HEAD).
        for n in 0..30 {
            let author = if n == 5 {
                "legacy-dev <legacy-dev@example.com>"
            } else {
                "Current Dev <current@example.com>"
            };
            run_git(
                dir.path(),
                &[
                    "commit",
                    "--allow-empty",
                    "--author",
                    author,
                    "-m",
                    &format!("commit {n}"),
                ],
            );
        }
        // `commit_graph_page_full` admits only a repository a person approved.
        crate::test_support::trust_repo(dir.path());

        let repo_path = dir
            .path()
            .canonicalize()
            .expect("canonicalize")
            .to_string_lossy()
            .into_owned();

        let payload = commit_graph_page_full(
            repo_path,
            10,
            Some("author:legacy-dev".to_string()),
            None,
            None,
            Some(RefScope::Named),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .expect("commit_graph_page_full should succeed");

        assert_eq!(payload.rows.len(), 1);
        assert_eq!(payload.rows[0].author_name, "legacy-dev");
        assert_eq!(payload.rows[0].summary, "commit 5");
        assert!(!payload.has_more);
    }
}
