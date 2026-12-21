// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Bounded LRU cache of solved commit-graph sessions for server-side viewport windowing.
//!
//! Large repositories (30k–100k+ commits) solve once in Rust and retain the
//! solved [`VisualCommitRow`] vector behind a compact session handle. The
//! frontend fetches only `[start_row .. start_row + count]` plus boundary
//! active-lane state and exact crossing edges entering `start_row`, keeping
//! IPC wire payloads and JSON decode costs O(viewport) instead of O(history).

use crate::graph::binary::extract_lane_segments;
use crate::graph::{LaneSegment, RefDecoration, SolvedCommitRow, SolvedGraph, VisualCommitRow};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// Maximum number of solved graph sessions retained simultaneously.
pub const MAX_CACHED_GRAPH_SESSIONS: usize = 4;

/// Strict aggregate memory budget across all retained graph sessions (256 MiB).
pub const MAX_CACHED_GRAPH_BYTES: usize = 256 * 1024 * 1024;

/// Default initial viewport slice size when a caller requests windowed loading.
pub const DEFAULT_VIEWPORT_SLICE_ROWS: usize = 250;

/// An edge whose child sits above `start_row` (`child_row < start_row`) and
/// whose target lands inside or crosses past the slice (`target_row >= start_row`).
///
/// Supplied by [`SolvedGraphSession::slice`] so `GraphRenderer` can stroke
/// long-span branch connectors accurately at any scroll offset without holding
/// the full commit array in the WebView.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CrossingEdge {
    pub child_row: usize,
    pub target_row: usize,
    pub from_lane: u32,
    pub to_lane: u32,
    pub color_index: u32,
    pub is_merge: bool,
}

/// One viewport slice of a cached solved commit graph.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CommitGraphSlice {
    pub handle: String,
    pub start_row: usize,
    pub total_rows: usize,
    pub max_lane: u32,
    pub rows: Vec<VisualCommitRow>,
    /// Active lanes (column indices) on the row immediately above `start_row`.
    pub boundary_active_lanes: Vec<u32>,
    /// Matching palette color indices for `boundary_active_lanes`.
    pub boundary_active_lane_colors: Vec<u32>,
    /// Non-dangling edges crossing into or through `[start_row .. start_row + rows.len())`
    /// from rows strictly above `start_row`.
    pub crossing_edges: Vec<CrossingEdge>,
}

/// Compact handle metadata returned for a cached graph session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphHandle {
    pub handle: String,
    pub total_rows: usize,
    pub max_lane: u32,
    pub head_id: Option<String>,
    pub refs: Vec<RefDecoration>,
    pub has_more: bool,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub notices: Vec<String>,
    #[serde(default)]
    pub mainline_id: Option<String>,
    #[serde(default)]
    pub mainline_name: Option<String>,
    #[serde(default)]
    pub graph_token: Option<String>,
    pub initial_slice: CommitGraphSlice,
}

/// Cache key identifying a repository view and optional settled state token.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SessionKey {
    pub repo_path: String,
    pub view_key: u64,
    pub graph_token: Option<String>,
}

/// One solved commit graph retained in Rust memory, indexed for O(slice) queries.
///
/// Stores compact [`SolvedCommitRow`]s alongside sorted [`LaneSegment`] intervals
/// rather than dense per-row `active_lanes` / `active_lane_colors` vectors, so
/// retained heap memory scales with `O(N + segments)` instead of `O(N × width)`
/// and [`Self::slice`] materializes active lanes only for `[start - 1 .. end)`.
pub struct SolvedGraphSession {
    pub handle: String,
    pub key: SessionKey,
    pub rows: Vec<SolvedCommitRow>,
    pub max_lane: u32,
    pub approx_bytes: usize,
    /// Sorted lane-lifecycle intervals `(start_row, end_row_excl, column, color)`.
    segments: Vec<LaneSegment>,
    /// Prefix maximum of `end_row_excl` over `segments`, enabling early
    /// termination during backwards active-lane queries.
    max_end_prefix: Vec<u32>,
    /// All non-dangling edges with `to_row_offset > 1`, sorted by `child_row` ascending.
    span_edges: Vec<CrossingEdge>,
    /// Prefix maximum of `target_row` over `span_edges`, enabling early termination
    /// during backwards crossing-edge scans.
    max_target_prefix: Vec<usize>,
}

impl SolvedGraphSession {
    /// Builds an indexed solved session from dense [`VisualCommitRow`]s,
    /// compressing per-row active-lane vectors into sparse [`LaneSegment`]s.
    pub fn new(handle: String, key: SessionKey, rows: Vec<VisualCommitRow>) -> Self {
        let mut active_max_lane = 0u32;
        for row in &rows {
            for &l in &row.active_lanes {
                active_max_lane = active_max_lane.max(l);
            }
        }
        let segments = extract_lane_segments(&rows, active_max_lane);
        let width = active_max_lane.saturating_add(1);
        let compact_rows: Vec<SolvedCommitRow> = rows.into_iter().map(Into::into).collect();
        Self::from_solved_graph(
            handle,
            key,
            SolvedGraph {
                rows: compact_rows,
                segments,
                width,
            },
        )
    }

    /// Builds an indexed solved session directly from a sparse [`SolvedGraph`]
    /// without allocating dense per-row `active_lanes` / `active_lane_colors`.
    pub fn from_solved_graph(handle: String, key: SessionKey, graph: SolvedGraph) -> Self {
        let SolvedGraph { rows, segments, .. } = graph;
        let mut max_lane: u32 = 0;
        let mut span_edges: Vec<CrossingEdge> = Vec::new();
        let mut approx_bytes: usize =
            std::mem::size_of::<Self>() + rows.capacity() * std::mem::size_of::<SolvedCommitRow>();
        let total = rows.len();

        let mut max_end_prefix = Vec::with_capacity(segments.len());
        let mut running_end = 0u32;
        for seg in &segments {
            max_lane = max_lane.max(seg.column);
            running_end = running_end.max(seg.end_row_excl);
            max_end_prefix.push(running_end);
        }
        approx_bytes += segments.capacity() * std::mem::size_of::<LaneSegment>()
            + max_end_prefix.capacity() * std::mem::size_of::<u32>();

        for (i, row) in rows.iter().enumerate() {
            max_lane = max_lane.max(row.lane);
            approx_bytes += row.id.capacity()
                + row.summary.capacity()
                + row.author_name.capacity()
                + row.author_email.capacity()
                + row.parent_ids.capacity() * std::mem::size_of::<String>()
                + row.parent_ids.iter().map(String::capacity).sum::<usize>()
                + row.connections.capacity() * std::mem::size_of::<crate::graph::LaneConnection>();

            for conn in &row.connections {
                if conn.is_dangling {
                    continue;
                }
                max_lane = max_lane.max(conn.to_lane);
                let offset = conn.to_row_offset as usize;
                let target = i.saturating_add(offset);
                if offset > 1 && target < total {
                    span_edges.push(CrossingEdge {
                        child_row: i,
                        target_row: target,
                        from_lane: conn.from_lane,
                        to_lane: conn.to_lane,
                        color_index: conn.color_index,
                        is_merge: conn.is_merge,
                    });
                }
            }
        }

        let mut max_target_prefix = Vec::with_capacity(span_edges.len());
        let mut running_max = 0usize;
        for edge in &span_edges {
            running_max = running_max.max(edge.target_row);
            max_target_prefix.push(running_max);
        }
        approx_bytes += span_edges.capacity() * std::mem::size_of::<CrossingEdge>()
            + max_target_prefix.capacity() * std::mem::size_of::<usize>();

        Self {
            handle,
            key,
            rows,
            max_lane,
            approx_bytes,
            segments,
            max_end_prefix,
            span_edges,
            max_target_prefix,
        }
    }

    /// Number of lane-lifecycle segments retained in this session.
    pub fn segment_count(&self) -> usize {
        self.segments.len()
    }

    /// Returns every non-dangling edge with `child_row < start_row && target_row >= start_row`,
    /// ordered by `child_row` ascending.
    pub fn crossing_edges_at(&self, start_row: usize) -> Vec<CrossingEdge> {
        let total = self.rows.len();
        if start_row == 0 || start_row >= total {
            return Vec::new();
        }

        let mut result = Vec::new();
        // 1. Multi-row edges (`to_row_offset > 1`) starting strictly above `start_row`.
        let hi = self.span_edges.partition_point(|e| e.child_row < start_row);
        let mut idx = hi;
        while idx > 0 {
            idx -= 1;
            if self.max_target_prefix[idx] < start_row {
                break;
            }
            let edge = &self.span_edges[idx];
            if edge.target_row >= start_row {
                result.push(edge.clone());
            }
        }
        result.reverse();

        // 2. Unit edges (`to_row_offset == 1`) from `start_row - 1` landing on `start_row`.
        let prev = start_row - 1;
        for conn in &self.rows[prev].connections {
            if !conn.is_dangling && conn.to_row_offset == 1 {
                result.push(CrossingEdge {
                    child_row: prev,
                    target_row: start_row,
                    from_lane: conn.from_lane,
                    to_lane: conn.to_lane,
                    color_index: conn.color_index,
                    is_merge: conn.is_merge,
                });
            }
        }

        result.sort_unstable_by_key(|e| (e.child_row, e.target_row, e.from_lane, e.to_lane));
        result
    }

    /// Extracts `[start_row .. start_row + count]` with boundary active-lane state
    /// and crossing edges without mutating any solved lane or offset.
    ///
    /// Reconstructs `boundary_active_lanes`, `boundary_active_lane_colors`, and
    /// per-row `active_lanes` / `active_lane_colors` strictly for the requested
    /// viewport range in `O(log S + viewport + active_width)` time.
    pub fn slice(&self, start_row: usize, count: usize) -> CommitGraphSlice {
        let total_rows = self.rows.len();
        let start = start_row.min(total_rows);
        let end = start.saturating_add(count).min(total_rows);
        let need_boundary = start > 0 && start < total_rows;
        let query_start = if need_boundary { start - 1 } else { start };
        let span_len = end.saturating_sub(query_start);

        let mut boundary_active_lanes = Vec::new();
        let mut boundary_active_lane_colors = Vec::new();
        let mut rows = Vec::with_capacity(end.saturating_sub(start));

        if span_len > 0 {
            // Collect all segments overlapping `[query_start, end)`.
            let hi = self
                .segments
                .partition_point(|s| (s.start_row as usize) < end);
            let mut local_segs: Vec<LaneSegment> = Vec::new();
            let mut idx = hi;
            while idx > 0 {
                idx -= 1;
                if (self.max_end_prefix[idx] as usize) <= query_start {
                    break;
                }
                let seg = self.segments[idx];
                if (seg.end_row_excl as usize) > query_start {
                    local_segs.push(seg);
                }
            }

            const NONE_SEG: usize = usize::MAX;
            let mut start_head = vec![NONE_SEG; span_len + 1];
            let mut start_next = vec![NONE_SEG; local_segs.len()];
            let mut end_head = vec![NONE_SEG; span_len + 1];
            let mut end_next = vec![NONE_SEG; local_segs.len()];
            let mut max_col = 0usize;
            for (s, seg) in local_segs.iter().enumerate() {
                let s_rel = (seg.start_row as usize).saturating_sub(query_start);
                let e_rel = (seg.end_row_excl as usize).min(end) - query_start;
                if s_rel < e_rel {
                    start_next[s] = start_head[s_rel];
                    start_head[s_rel] = s;
                    end_next[s] = end_head[e_rel];
                    end_head[e_rel] = s;
                    max_col = max_col.max(seg.column as usize);
                }
            }

            let dense_width = max_col + 1;
            if dense_width <= 4096 {
                const INACTIVE_COL: u32 = u32::MAX;
                let mut active_color = vec![INACTIVE_COL; dense_width];
                let mut active_count = 0usize;

                for rel in 0..span_len {
                    let mut s = end_head[rel];
                    while s != NONE_SEG {
                        let col = local_segs[s].column as usize;
                        if active_color[col] != INACTIVE_COL {
                            active_color[col] = INACTIVE_COL;
                            active_count -= 1;
                        }
                        s = end_next[s];
                    }
                    let mut s = start_head[rel];
                    while s != NONE_SEG {
                        let col = local_segs[s].column as usize;
                        if active_color[col] == INACTIVE_COL {
                            active_count += 1;
                        }
                        active_color[col] = local_segs[s].color;
                        s = start_next[s];
                    }

                    let mut active_lanes = Vec::with_capacity(active_count);
                    let mut active_lane_colors = Vec::with_capacity(active_count);
                    for (col, &lane_color) in active_color.iter().enumerate() {
                        if lane_color != INACTIVE_COL {
                            active_lanes.push(col as u32);
                            active_lane_colors.push(lane_color);
                        }
                    }

                    let abs_row = query_start + rel;
                    if need_boundary && rel == 0 {
                        boundary_active_lanes = active_lanes;
                        boundary_active_lane_colors = active_lane_colors;
                    } else {
                        rows.push(
                            self.rows[abs_row].to_visual_row(active_lanes, active_lane_colors),
                        );
                    }
                }
            } else {
                let mut active: BTreeMap<u32, u32> = BTreeMap::new();
                for rel in 0..span_len {
                    let mut s = end_head[rel];
                    while s != NONE_SEG {
                        active.remove(&local_segs[s].column);
                        s = end_next[s];
                    }
                    let mut s = start_head[rel];
                    while s != NONE_SEG {
                        active.insert(local_segs[s].column, local_segs[s].color);
                        s = start_next[s];
                    }

                    let mut active_lanes = Vec::with_capacity(active.len());
                    let mut active_lane_colors = Vec::with_capacity(active.len());
                    for (&col, &lane_color) in &active {
                        active_lanes.push(col);
                        active_lane_colors.push(lane_color);
                    }

                    let abs_row = query_start + rel;
                    if need_boundary && rel == 0 {
                        boundary_active_lanes = active_lanes;
                        boundary_active_lane_colors = active_lane_colors;
                    } else {
                        rows.push(
                            self.rows[abs_row].to_visual_row(active_lanes, active_lane_colors),
                        );
                    }
                }
            }
        }

        let crossing_edges = self.crossing_edges_at(start);
        CommitGraphSlice {
            handle: self.handle.clone(),
            start_row: start,
            total_rows,
            max_lane: self.max_lane,
            rows,
            boundary_active_lanes,
            boundary_active_lane_colors,
            crossing_edges,
        }
    }
}

struct CacheEntry {
    key: SessionKey,
    session: Arc<SolvedGraphSession>,
}

/// Bounded LRU cache of solved commit-graph sessions.
///
/// Ordered oldest-first (front = least recently used, back = most recently used).
/// With `MAX_CACHED_GRAPH_SESSIONS <= 4`, linear scans over the `VecDeque` are
/// cache-line-local and avoid secondary index bookkeeping bugs.
pub struct GraphSessionCache {
    max_sessions: usize,
    max_bytes: usize,
    total_bytes: usize,
    entries: VecDeque<CacheEntry>,
}

static HANDLE_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_handle() -> String {
    let id = HANDLE_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("gh-{id}")
}

impl GraphSessionCache {
    pub fn new(max_sessions: usize, max_bytes: usize) -> Self {
        Self {
            max_sessions: max_sessions.max(1),
            max_bytes: max_bytes.max(1),
            total_bytes: 0,
            entries: VecDeque::with_capacity(max_sessions.max(1)),
        }
    }

    /// Stores a solved graph, replacing any prior session for the same `(repo_path, view_key)`
    /// and evicting least-recently-used entries until entry and memory caps hold.
    pub fn insert(
        &mut self,
        key: SessionKey,
        rows: Vec<VisualCommitRow>,
    ) -> Arc<SolvedGraphSession> {
        let session = Arc::new(SolvedGraphSession::new(next_handle(), key.clone(), rows));
        self.insert_session(key, session)
    }

    /// Stores a compact [`SolvedGraph`] directly without materializing dense
    /// per-row active-lane vectors, enforcing LRU and byte caps.
    pub fn insert_solved(
        &mut self,
        key: SessionKey,
        graph: SolvedGraph,
    ) -> Arc<SolvedGraphSession> {
        let session = Arc::new(SolvedGraphSession::from_solved_graph(
            next_handle(),
            key.clone(),
            graph,
        ));
        self.insert_session(key, session)
    }

    fn insert_session(
        &mut self,
        key: SessionKey,
        session: Arc<SolvedGraphSession>,
    ) -> Arc<SolvedGraphSession> {
        // Replace stale sessions for the same repo + view so reloads never leak handles.
        self.remove_where(|e| e.key.repo_path == key.repo_path && e.key.view_key == key.view_key);

        let incoming_bytes = session.approx_bytes;

        while self.entries.len() >= self.max_sessions
            || (!self.entries.is_empty()
                && self.total_bytes.saturating_add(incoming_bytes) > self.max_bytes)
        {
            if let Some(evicted) = self.entries.pop_front() {
                self.total_bytes = self
                    .total_bytes
                    .saturating_sub(evicted.session.approx_bytes);
            } else {
                break;
            }
        }

        self.total_bytes = self.total_bytes.saturating_add(incoming_bytes);
        self.entries.push_back(CacheEntry {
            key,
            session: Arc::clone(&session),
        });
        session
    }

    /// Looks up a session by handle and marks it most recently used.
    pub fn get_by_handle(&mut self, handle: &str) -> Option<Arc<SolvedGraphSession>> {
        let pos = self
            .entries
            .iter()
            .position(|e| e.session.handle == handle)?;
        let entry = self.entries.remove(pos)?;
        let session = Arc::clone(&entry.session);
        self.entries.push_back(entry);
        Some(session)
    }

    /// Looks up a session by `(repo_path, view_key, graph_token)` and touches its recency.
    /// Used by `unchanged` / `window_unchanged` reloads to reuse the cached session without
    /// re-solving or churning the cache.
    pub fn touch_by_token(
        &mut self,
        repo_path: &str,
        view_key: u64,
        graph_token: &str,
    ) -> Option<Arc<SolvedGraphSession>> {
        let pos = self.entries.iter().position(|e| {
            e.key.repo_path == repo_path
                && e.key.view_key == view_key
                && e.key.graph_token.as_deref() == Some(graph_token)
        })?;
        let entry = self.entries.remove(pos)?;
        let session = Arc::clone(&entry.session);
        self.entries.push_back(entry);
        Some(session)
    }

    /// Updates the stored `graph_token` for a session after a `window_unchanged` reload
    /// (same rows, moved refs) in O(1) without re-solving or cloning the row buffer.
    pub fn update_token_for_view(
        &mut self,
        repo_path: &str,
        view_key: u64,
        old_token: &str,
        new_token: Option<String>,
    ) -> Option<String> {
        let pos = self.entries.iter().position(|e| {
            e.key.repo_path == repo_path
                && e.key.view_key == view_key
                && e.key.graph_token.as_deref() == Some(old_token)
        })?;
        let mut entry = self.entries.remove(pos)?;
        let handle = entry.session.handle.clone();
        entry.key.graph_token = new_token;
        self.entries.push_back(entry);
        Some(handle)
    }

    /// Evicts all sessions belonging to `repo_path` (e.g., on repo close).
    pub fn evict_repo(&mut self, repo_path: &str) -> usize {
        self.remove_where(|e| e.key.repo_path == repo_path)
    }

    /// Number of retained sessions.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Approximate total heap bytes retained across all cached sessions.
    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    fn remove_where(&mut self, mut predicate: impl FnMut(&CacheEntry) -> bool) -> usize {
        let mut removed = 0usize;
        let mut idx = 0usize;
        while idx < self.entries.len() {
            if predicate(&self.entries[idx]) {
                if let Some(evicted) = self.entries.remove(idx) {
                    self.total_bytes = self
                        .total_bytes
                        .saturating_sub(evicted.session.approx_bytes);
                    removed += 1;
                }
            } else {
                idx += 1;
            }
        }
        removed
    }
}

static GLOBAL_GRAPH_CACHE: OnceLock<Mutex<GraphSessionCache>> = OnceLock::new();

/// Process-wide bounded LRU cache of solved commit-graph sessions.
pub fn global_graph_cache() -> &'static Mutex<GraphSessionCache> {
    GLOBAL_GRAPH_CACHE.get_or_init(|| {
        Mutex::new(GraphSessionCache::new(
            MAX_CACHED_GRAPH_SESSIONS,
            MAX_CACHED_GRAPH_BYTES,
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analyzer::CommitFilter;
    use crate::commands::{assemble_commit_graph, GraphNotes};
    use crate::graph::RawCommitNode;

    fn make_raw(n: usize, parents: Vec<String>) -> RawCommitNode {
        RawCommitNode {
            id: format!("{n:040x}"),
            parent_ids: parents,
            timestamp: 1_700_000_000 + n as i64,
            author_name: "Ada Lovelace".to_string(),
            author_email: "ada@example.com".to_string(),
            summary: format!("commit {n}"),
        }
    }

    /// Builds a 5,000-row multi-branch graph with:
    /// - regular side-branch merges every 12 commits,
    /// - long-span merges spanning hundreds of rows (e.g., 400 and 1,500 rows),
    /// - dangling stubs whose parents lie outside the window.
    fn multi_branch_5k_history() -> Vec<RawCommitNode> {
        let count = 5_000usize;
        let mut commits = Vec::with_capacity(count);
        let mut i = 0usize;
        while i < count {
            let remaining = count - i;
            if i == 100 && remaining > 1_600 {
                // Long-span merge connecting row 100 to row 1,600.
                commits.push(make_raw(
                    i,
                    vec![format!("{:040x}", i + 1), format!("{:040x}", i + 1_500)],
                ));
                i += 1;
            } else if i == 1_200 && remaining > 500 {
                // Medium-long-span merge connecting row 1,200 to row 1,650.
                commits.push(make_raw(
                    i,
                    vec![format!("{:040x}", i + 1), format!("{:040x}", i + 450)],
                ));
                i += 1;
            } else if i % 250 == 17 && remaining > 1 {
                // Dangling stub parent outside the window alongside a live first parent.
                commits.push(make_raw(
                    i,
                    vec![format!("{:040x}", i + 1), format!("ghost-{i:034x}")],
                ));
                i += 1;
            } else if remaining > 5 && i.is_multiple_of(12) {
                // Merge of a 3-commit side branch.
                commits.push(make_raw(
                    i,
                    vec![format!("{:040x}", i + 4), format!("{:040x}", i + 1)],
                ));
                commits.push(make_raw(i + 1, vec![format!("{:040x}", i + 2)]));
                commits.push(make_raw(i + 2, vec![format!("{:040x}", i + 3)]));
                commits.push(make_raw(i + 3, vec![format!("{:040x}", i + 4)]));
                i += 4;
            } else {
                let parents = if i + 1 < count {
                    vec![format!("{:040x}", i + 1)]
                } else {
                    // Window-cut dangling tail at the very bottom.
                    vec!["out-of-window-parent".to_string()]
                };
                commits.push(make_raw(i, parents));
                i += 1;
            }
        }
        commits.truncate(count);
        commits
    }

    #[test]
    fn viewport_slice_matches_full_assemble_commit_graph_at_arbitrary_offsets() {
        let raw = multi_branch_5k_history();
        let full = assemble_commit_graph(
            raw,
            5_000,
            &CommitFilter::default(),
            Vec::new(),
            Some("main"),
            Some(format!("{:040x}", 0usize)),
            GraphNotes::default(),
        );
        assert_eq!(full.rows.len(), 5_000);

        let session = SolvedGraphSession::new(
            "gh-parity".to_string(),
            SessionKey {
                repo_path: "/repo/parity".to_string(),
                view_key: 42,
                graph_token: Some("tok-1".to_string()),
            },
            full.rows.clone(),
        );

        // Offsets covering start, across the 1,500-row long merge, across dangling stubs,
        // mid-history, and the tail boundary.
        let offsets = [
            0usize, 1, 99, 100, 101, 250, 750, 1_200, 1_400, 1_600, 3_333, 4_850, 4_999,
        ];
        let slice_len = 250usize;

        for start in offsets {
            let slice = session.slice(start, slice_len);
            let expected_end = (start + slice_len).min(full.rows.len());
            assert_eq!(slice.start_row, start);
            assert_eq!(slice.total_rows, full.rows.len());
            assert_eq!(slice.rows.len(), expected_end - start);

            // Every sliced row, active lane, active lane color, and connection matches full output.
            for (offset, row) in slice.rows.iter().enumerate() {
                assert_eq!(
                    row,
                    &full.rows[start + offset],
                    "row mismatch at start={start}, offset={offset}"
                );
            }

            // Boundary active lanes match the row immediately above `start`.
            if start > 0 {
                assert_eq!(
                    slice.boundary_active_lanes,
                    full.rows[start - 1].active_lanes
                );
                assert_eq!(
                    slice.boundary_active_lane_colors,
                    full.rows[start - 1].active_lane_colors
                );
            } else {
                assert!(slice.boundary_active_lanes.is_empty());
                assert!(slice.boundary_active_lane_colors.is_empty());
            }

            // Independently compute every non-dangling edge with child < start && target >= start.
            let mut expected_crossing = Vec::new();
            for (child, row) in full.rows.iter().enumerate().take(start) {
                for conn in &row.connections {
                    if conn.is_dangling {
                        continue;
                    }
                    let target = child + conn.to_row_offset as usize;
                    if target >= start && target < full.rows.len() {
                        expected_crossing.push(CrossingEdge {
                            child_row: child,
                            target_row: target,
                            from_lane: conn.from_lane,
                            to_lane: conn.to_lane,
                            color_index: conn.color_index,
                            is_merge: conn.is_merge,
                        });
                    }
                }
            }
            expected_crossing
                .sort_unstable_by_key(|e| (e.child_row, e.target_row, e.from_lane, e.to_lane));
            assert_eq!(
                slice.crossing_edges, expected_crossing,
                "crossing edges mismatch at start={start}"
            );
        }

        // Verify the 1,500-row merge (child 100 -> target 1,600) is present when sliced at row 750.
        let mid = session.slice(750, 250);
        assert!(
            mid.crossing_edges
                .iter()
                .any(|e| e.child_row == 100 && e.target_row == 1_600),
            "expected long-span merge edge 100 -> 1600 to appear in crossing_edges at start=750"
        );
    }

    #[test]
    fn cache_enforces_lru_entry_cap_and_repo_eviction() {
        let mut cache = GraphSessionCache::new(2, 64 * 1024 * 1024);
        let make_rows = |id: &str| {
            assemble_commit_graph(
                vec![make_raw(1, vec![])],
                10,
                &CommitFilter::default(),
                Vec::new(),
                Some(id),
                None,
                GraphNotes::default(),
            )
            .rows
        };

        let s1 = cache.insert(
            SessionKey {
                repo_path: "/r/1".into(),
                view_key: 1,
                graph_token: Some("t1".into()),
            },
            make_rows("1"),
        );
        let s2 = cache.insert(
            SessionKey {
                repo_path: "/r/2".into(),
                view_key: 2,
                graph_token: Some("t2".into()),
            },
            make_rows("2"),
        );
        assert_eq!(cache.len(), 2);

        // Touch s1 so s2 becomes the LRU victim.
        assert!(cache.get_by_handle(&s1.handle).is_some());

        let s3 = cache.insert(
            SessionKey {
                repo_path: "/r/3".into(),
                view_key: 3,
                graph_token: Some("t3".into()),
            },
            make_rows("3"),
        );
        assert_eq!(cache.len(), 2);
        assert!(
            cache.get_by_handle(&s2.handle).is_none(),
            "s2 should be LRU-evicted"
        );
        assert!(cache.get_by_handle(&s1.handle).is_some());
        assert!(cache.get_by_handle(&s3.handle).is_some());

        assert_eq!(cache.evict_repo("/r/1"), 1);
        assert!(cache.get_by_handle(&s1.handle).is_none());
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn from_solved_graph_matches_dense_slices_and_reduces_approx_bytes() {
        // Build a 600-commit multi-branch graph with frequent side branches so
        // dense active_lanes vectors are non-trivial.
        let mut commits = Vec::with_capacity(600);
        let mut next = 600usize;
        while next > 0 && commits.len() < 600 {
            if next > 5 && next.is_multiple_of(8) {
                commits.push(make_raw(
                    next,
                    vec![format!("{:040x}", next - 4), format!("{:040x}", next - 1)],
                ));
                commits.push(make_raw(next - 1, vec![format!("{:040x}", next - 2)]));
                commits.push(make_raw(next - 2, vec![format!("{:040x}", next - 3)]));
                commits.push(make_raw(next - 3, vec![format!("{:040x}", next - 4)]));
                next -= 4;
            } else {
                let parents = if next > 1 {
                    vec![format!("{:040x}", next - 1)]
                } else {
                    Vec::new()
                };
                commits.push(make_raw(next, parents));
                next -= 1;
            }
        }
        let solved = crate::graph::LaneSolver::new(12).solve_sparse(commits);
        let dense_rows = solved.to_visual_rows();

        // Compute what dense storage alone would have cost for active_lanes + active_lane_colors.
        let dense_lane_bytes: usize = dense_rows
            .iter()
            .map(|r| {
                r.active_lanes.capacity() * std::mem::size_of::<u32>()
                    + r.active_lane_colors.capacity() * std::mem::size_of::<u32>()
                    + 2 * std::mem::size_of::<Vec<u32>>()
            })
            .sum();

        let key = SessionKey {
            repo_path: "/r/sparse".into(),
            view_key: 42,
            graph_token: Some("tok-sparse".into()),
        };
        let from_dense = SolvedGraphSession::new("h-cmp".into(), key.clone(), dense_rows.clone());
        let from_sparse = SolvedGraphSession::from_solved_graph("h-cmp".into(), key, solved);

        assert_eq!(from_sparse.approx_bytes, from_dense.approx_bytes);
        assert_eq!(from_sparse.segment_count(), from_dense.segment_count());
        let sparse_seg_bytes = from_sparse.segment_count()
            * (std::mem::size_of::<LaneSegment>() + std::mem::size_of::<u32>());
        assert!(
            sparse_seg_bytes < dense_lane_bytes,
            "sparse segments ({sparse_seg_bytes} B) should use less memory than dense per-row active lanes ({dense_lane_bytes} B)"
        );

        for start in [0, 1, 77, 250, 599] {
            let s_sparse = from_sparse.slice(start, 64);
            let s_dense = from_dense.slice(start, 64);
            assert_eq!(s_sparse, s_dense, "slice mismatch at start={start}");
            for (idx, row) in s_sparse.rows.iter().enumerate() {
                assert_eq!(row, &dense_rows[start + idx]);
            }
        }
    }
}
