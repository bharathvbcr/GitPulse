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
use crate::graph::{
    LaneSegment, PrefixSolveResult, RawCommitNode, RefDecoration, SolvedCommitRow, SolvedGraph,
    SolverFrontier, VisualCommitRow,
};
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

/// Span threshold (in rows) above which a connector is rendered by the frontend
/// long-connector overlay (`GraphRenderer.drawLongConnectors`) rather than baked
/// into static strip tiles. Must stay synchronized with `LOOKBACK_ROWS` in
/// `src/lib/canvas/GraphRenderer.ts`.
pub const LONG_EDGE_LOOKBACK_ROWS: usize = 60;

/// A non-dangling edge crossing either boundary of a viewport slice:
/// - top-crossing: `child_row < start_row && target_row >= start_row`, or
/// - bottom-exiting long or closing: `start_row <= child_row < end_row && target_row >= end_row`
///   where either `target_row - child_row > LONG_EDGE_LOOKBACK_ROWS` or
///   `!is_merge && from_lane != to_lane`.
///
/// Supplied by [`SolvedGraphSession::slice`] so `GraphRenderer` can stroke
/// long-span branch connectors and hit-test closing descents accurately at any
/// scroll offset without holding the full commit array in the WebView.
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
    /// Non-dangling edges crossing into `[start_row .. start_row + rows.len())`
    /// from rows strictly above `start_row`, plus bottom-exiting long or closing
    /// edges starting inside the slice and targeting rows at or below the slice end.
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

/// Unified persistent session metadata retained alongside solved rows.
///
/// Replaces the separate `GraphWindowCache` so tip IDs, rewrite stamps,
/// mainline anchors, coarsened ref-boundary digests, and compact solver
/// frontier metadata share one bounded store with [`SolvedGraphSession`].
#[derive(Debug, Clone, Default)]
pub struct SessionMetadata {
    pub tip_ids: Vec<String>,
    pub history_rewrite_stamp: Option<u64>,
    pub mainline_id: Option<String>,
    pub mainline_name: Option<String>,
    pub mainline_signature: u64,
    pub has_more: bool,
    /// Optional extra `max_commits + 1` probe commit when `has_more` is true,
    /// allowing fallback solves to reconstruct the exact window without a
    /// duplicate `Vec<RawCommitNode>` clone.
    pub probe_tail: Option<RawCommitNode>,
    /// Digest of pinned ref/HEAD/mainline commit boundaries for coarsened or
    /// collapsed sessions, enabling `window_unchanged: true` on ref-only moves.
    pub pinned_ref_digest: Option<u64>,
    pub is_coarsened_or_collapsed: bool,
    pub assembly_notices: Vec<String>,
    pub window_hash: u64,
    pub frontier: Option<SolverFrontier>,
}

impl SessionMetadata {
    fn approx_heap_bytes(&self) -> usize {
        let tip_bytes: usize = self.tip_ids.capacity() * std::mem::size_of::<String>()
            + self.tip_ids.iter().map(String::capacity).sum::<usize>();
        let mainline_bytes = self.mainline_id.as_ref().map_or(0, String::capacity)
            + self.mainline_name.as_ref().map_or(0, String::capacity);
        let notice_bytes: usize = self.assembly_notices.capacity() * std::mem::size_of::<String>()
            + self
                .assembly_notices
                .iter()
                .map(String::capacity)
                .sum::<usize>();
        let probe_bytes = self.probe_tail.as_ref().map_or(0, |c| {
            c.id.capacity()
                + c.summary.capacity()
                + c.author_name.capacity()
                + c.author_email.capacity()
                + c.parent_ids.capacity() * std::mem::size_of::<String>()
                + c.parent_ids.iter().map(String::capacity).sum::<usize>()
        });
        tip_bytes + mainline_bytes + notice_bytes + probe_bytes
    }
}

fn solved_row_heap_bytes(row: &SolvedCommitRow) -> usize {
    row.id.capacity()
        + row.summary.capacity()
        + row.author_name.capacity()
        + row.author_email.capacity()
        + row.parent_ids.capacity() * std::mem::size_of::<String>()
        + row.parent_ids.iter().map(String::capacity).sum::<usize>()
        + row.connections.capacity() * std::mem::size_of::<crate::graph::LaneConnection>()
}

/// One solved commit graph retained in Rust memory, indexed for O(slice) queries
/// and incremental prefix re-solving.
///
/// Stores compact [`SolvedCommitRow`]s alongside sorted [`LaneSegment`] intervals
/// rather than dense per-row `active_lanes` / `active_lane_colors` vectors, so
/// retained heap memory scales with `O(N + segments)` instead of `O(N × width)`
/// and [`Self::slice`] materializes active lanes only for `[start - 1 .. end)`.
#[derive(Clone)]
pub struct SolvedGraphSession {
    pub handle: String,
    pub key: SessionKey,
    pub rows: Vec<SolvedCommitRow>,
    pub max_lane: u32,
    pub approx_bytes: usize,
    pub metadata: SessionMetadata,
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
        Self::with_metadata(handle, key, rows, SessionMetadata::default())
    }

    /// Builds an indexed solved session from dense [`VisualCommitRow`]s with
    /// unified [`SessionMetadata`], compressing per-row active-lane vectors
    /// into sparse [`LaneSegment`]s.
    pub fn with_metadata(
        handle: String,
        key: SessionKey,
        rows: Vec<VisualCommitRow>,
        metadata: SessionMetadata,
    ) -> Self {
        let mut active_max_lane = 0u32;
        for row in &rows {
            for &l in &row.active_lanes {
                active_max_lane = active_max_lane.max(l);
            }
        }
        let segments = extract_lane_segments(&rows, active_max_lane);
        let width = active_max_lane.saturating_add(1);
        let compact_rows: Vec<SolvedCommitRow> = rows.into_iter().map(Into::into).collect();
        Self::from_solved_graph_with_metadata(
            handle,
            key,
            SolvedGraph {
                rows: compact_rows,
                segments,
                width,
            },
            metadata,
        )
    }

    /// Builds an indexed solved session directly from a sparse [`SolvedGraph`]
    /// without allocating dense per-row `active_lanes` / `active_lane_colors`.
    pub fn from_solved_graph(handle: String, key: SessionKey, graph: SolvedGraph) -> Self {
        Self::from_solved_graph_with_metadata(handle, key, graph, SessionMetadata::default())
    }

    /// Builds an indexed solved session directly from a sparse [`SolvedGraph`]
    /// with unified [`SessionMetadata`].
    pub fn from_solved_graph_with_metadata(
        handle: String,
        key: SessionKey,
        graph: SolvedGraph,
        metadata: SessionMetadata,
    ) -> Self {
        let SolvedGraph { rows, segments, .. } = graph;
        let mut max_lane: u32 = 0;
        let mut span_edges: Vec<CrossingEdge> = Vec::new();
        let mut approx_bytes: usize = std::mem::size_of::<Self>()
            + rows.capacity() * std::mem::size_of::<SolvedCommitRow>()
            + metadata.approx_heap_bytes();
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
            approx_bytes += solved_row_heap_bytes(row);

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
            metadata,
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

    /// Sorted lane-lifecycle segments retained in this session.
    pub fn segments(&self) -> &[LaneSegment] {
        &self.segments
    }

    /// Prefix maximum of `end_row_excl` over [`Self::segments`].
    pub fn max_end_prefix(&self) -> &[u32] {
        &self.max_end_prefix
    }

    /// Returns a cloned [`SolvedGraph`] view of this session for direct sparse
    /// `GPBG` v1 binary encoding without materializing dense per-row active lanes.
    pub fn to_solved_graph(&self) -> SolvedGraph {
        SolvedGraph {
            rows: self.rows.clone(),
            segments: self.segments.clone(),
            width: if self.rows.is_empty() {
                0
            } else {
                self.max_lane.saturating_add(1)
            },
        }
    }

    /// Returns true if `lane` is active on `row_idx`, queried directly against
    /// sparse [`LaneSegment`] intervals in `O(log S + active_width)` time.
    pub fn is_lane_active_at(&self, row_idx: usize, lane: u32) -> bool {
        let target = row_idx as u32;
        let hi = self.segments.partition_point(|s| s.start_row <= target);
        let mut idx = hi;
        while idx > 0 {
            idx -= 1;
            if self.max_end_prefix[idx] <= target {
                break;
            }
            let seg = &self.segments[idx];
            if seg.column == lane && seg.end_row_excl > target {
                return true;
            }
        }
        false
    }

    /// Incrementally applies a converged [`PrefixSolveResult`] onto `prior`,
    /// moving the untouched suffix rows without cloning when `prior` is unshared
    /// (`Arc::try_unwrap`), shifting `segments` / `max_end_prefix` and
    /// `span_edges` / `max_target_prefix` in `O(prefix + segments + span_edges)` time.
    ///
    /// Returns `Err(prior)` if tail truncation creates a dangling-tail stub
    /// conflict with an immediately following segment on the same lane,
    /// returning `prior` untouched so the caller can fall back to a full solve.
    pub fn apply_incremental_prefix(
        prior: Arc<Self>,
        new_handle: String,
        new_key: SessionKey,
        solved: PrefixSolveResult,
        mut new_metadata: SessionMetadata,
    ) -> Result<Self, Arc<Self>> {
        let k = solved.added_count;
        let c = solved.converged_at_old_row;
        let m_kept = solved.kept_suffix_end;
        let m = prior.rows.len();
        if c > m_kept || m_kept > m || solved.prefix_rows.len() != k + c {
            return Err(prior);
        }
        let new_total = k + m_kept;

        // Check tail truncation (`m_kept < m`): find every edge in `prior`
        // crossing `m_kept` so edges whose target was dropped become dangling.
        let truncated_edges = if m_kept < m {
            prior.crossing_edges_at(m_kept)
        } else {
            Vec::new()
        };
        for edge in &truncated_edges {
            if edge.child_row >= c && edge.child_row + 1 < m_kept {
                let row = &prior.rows[edge.child_row];
                let continues_same_lane_in_window = row.connections.iter().any(|conn| {
                    !conn.is_dangling
                        && conn.to_lane == row.lane
                        && edge.child_row + (conn.to_row_offset as usize) < m_kept
                });
                if !continues_same_lane_in_window
                    && prior.is_lane_active_at(edge.child_row + 1, row.lane)
                {
                    // Turning `edge.child_row` into a dangling tail would pad
                    // its column into `edge.child_row + 1`, colliding with the
                    // next segment on that column. Fall back to full solve.
                    return Err(prior);
                }
            }
        }

        // Build shifted sparse `segments` incrementally:
        // 1. Extract prefix segments covering `0..(k + c)` from `solved.prefix_rows`.
        // 2. Shift surviving suffix segments from `prior.segments` overlapping `[c..m_kept)`.
        // 3. Coalesce boundary segments on the same `(column, color)` meeting at `k + c`.
        let mut prefix_max_lane = 0u32;
        for row in &solved.prefix_rows {
            prefix_max_lane = prefix_max_lane.max(row.lane);
            for &l in &row.active_lanes {
                prefix_max_lane = prefix_max_lane.max(l);
            }
        }
        let mut new_segments = extract_lane_segments(&solved.prefix_rows, prefix_max_lane);
        let boundary = (k + c) as u32;
        let c_u32 = c as u32;
        let m_kept_u32 = m_kept as u32;
        let k_u32 = k as u32;
        let mut boundary_idx_by_col: BTreeMap<(u32, u32), usize> = BTreeMap::new();
        for (idx, seg) in new_segments.iter().enumerate() {
            if seg.end_row_excl == boundary {
                boundary_idx_by_col.insert((seg.column, seg.color), idx);
            }
        }
        for seg in &prior.segments {
            if seg.start_row >= m_kept_u32 {
                break;
            }
            if seg.end_row_excl <= c_u32 {
                continue;
            }
            let clamped_start = seg.start_row.max(c_u32);
            let clamped_end = seg.end_row_excl.min(m_kept_u32);
            if clamped_start >= clamped_end {
                continue;
            }
            let shifted_start = clamped_start + k_u32;
            let shifted_end = clamped_end + k_u32;
            if shifted_start == boundary {
                if let Some(&prefix_idx) = boundary_idx_by_col.get(&(seg.column, seg.color)) {
                    new_segments[prefix_idx].end_row_excl = shifted_end;
                    continue;
                }
            }
            new_segments.push(LaneSegment {
                start_row: shifted_start,
                end_row_excl: shifted_end,
                column: seg.column,
                color: seg.color,
            });
        }
        new_segments.sort_unstable_by_key(|s| (s.start_row, s.column));
        let mut new_max_end_prefix = Vec::with_capacity(new_segments.len());
        let mut running_end = 0u32;
        let mut max_lane = prior.max_lane.max(solved.frontier.max_lane);
        for seg in &new_segments {
            max_lane = max_lane.max(seg.column);
            running_end = running_end.max(seg.end_row_excl);
            new_max_end_prefix.push(running_end);
        }

        // Build shifted `span_edges` incrementally:
        // 1. New edges from `solved.prefix_rows[0..(k + c)]`
        // 2. Existing suffix edges from `prior.span_edges` with `child_row >= c`,
        //    shifted by `+k` and filtered to `new_target < new_total`.
        let suffix_span_start = prior.span_edges.partition_point(|e| e.child_row < c);
        let mut new_span_edges = Vec::with_capacity(
            prior
                .span_edges
                .len()
                .saturating_sub(suffix_span_start)
                .saturating_add(k + c),
        );
        let mut prefix_heap_bytes = 0usize;
        let compact_prefix: Vec<SolvedCommitRow> = solved
            .prefix_rows
            .into_iter()
            .enumerate()
            .map(|(i, row)| {
                let compact: SolvedCommitRow = row.into();
                max_lane = max_lane.max(compact.lane);
                prefix_heap_bytes += solved_row_heap_bytes(&compact);
                for conn in &compact.connections {
                    if conn.is_dangling {
                        continue;
                    }
                    max_lane = max_lane.max(conn.to_lane);
                    let offset = conn.to_row_offset as usize;
                    let target = i.saturating_add(offset);
                    if offset > 1 && target < new_total {
                        new_span_edges.push(CrossingEdge {
                            child_row: i,
                            target_row: target,
                            from_lane: conn.from_lane,
                            to_lane: conn.to_lane,
                            color_index: conn.color_index,
                            is_merge: conn.is_merge,
                        });
                    }
                }
                compact
            })
            .collect();

        for edge in &prior.span_edges[suffix_span_start..] {
            let new_child = edge.child_row + k;
            let new_target = edge.target_row + k;
            if new_target < new_total {
                new_span_edges.push(CrossingEdge {
                    child_row: new_child,
                    target_row: new_target,
                    from_lane: edge.from_lane,
                    to_lane: edge.to_lane,
                    color_index: edge.color_index,
                    is_merge: edge.is_merge,
                });
            }
        }

        let mut new_max_target_prefix = Vec::with_capacity(new_span_edges.len());
        let mut running_max = 0usize;
        for edge in &new_span_edges {
            running_max = running_max.max(edge.target_row);
            new_max_target_prefix.push(running_max);
        }

        // Compute delta heap bytes without scanning all 100k suffix rows.
        let old_overhead = std::mem::size_of::<Self>()
            + prior.rows.capacity() * std::mem::size_of::<SolvedCommitRow>()
            + prior.metadata.approx_heap_bytes()
            + prior.segments.capacity() * std::mem::size_of::<LaneSegment>()
            + prior.max_end_prefix.capacity() * std::mem::size_of::<u32>()
            + prior.span_edges.capacity() * std::mem::size_of::<CrossingEdge>()
            + prior.max_target_prefix.capacity() * std::mem::size_of::<usize>();
        let old_all_rows_heap = prior.approx_bytes.saturating_sub(old_overhead);
        let dropped_prefix_heap: usize = prior.rows[..c].iter().map(solved_row_heap_bytes).sum();
        let dropped_tail_heap: usize = prior.rows[m_kept..m]
            .iter()
            .map(solved_row_heap_bytes)
            .sum();
        let kept_suffix_heap = old_all_rows_heap
            .saturating_sub(dropped_prefix_heap)
            .saturating_sub(dropped_tail_heap);

        new_metadata.frontier = Some(solved.frontier);

        // Assemble `new_rows`: reuse `owned.rows` allocation in place when
        // `prior` is unshared (`Arc::try_unwrap`).
        let mut new_rows = match Arc::try_unwrap(prior) {
            Ok(mut owned) => {
                owned.rows.truncate(m_kept);
                owned.rows.splice(0..c, compact_prefix);
                owned.rows
            }
            Err(shared) => {
                let mut rows = Vec::with_capacity(new_total);
                rows.extend(compact_prefix);
                rows.extend_from_slice(&shared.rows[c..m_kept]);
                rows
            }
        };

        // Patch any suffix edges whose target was truncated off the bottom.
        for edge in &truncated_edges {
            if edge.child_row >= c {
                let new_idx = edge.child_row + k;
                let row = &mut new_rows[new_idx];
                let lane = row.lane;
                let color = row.color_index;
                for conn in &mut row.connections {
                    if !conn.is_dangling && new_idx + conn.to_row_offset as usize >= new_total {
                        conn.is_dangling = true;
                        conn.to_lane = lane;
                        conn.to_row_offset = 1;
                        conn.color_index = color;
                    }
                }
            }
        }

        let approx_bytes = std::mem::size_of::<Self>()
            + new_rows.capacity() * std::mem::size_of::<SolvedCommitRow>()
            + prefix_heap_bytes
            + kept_suffix_heap
            + new_metadata.approx_heap_bytes()
            + new_segments.capacity() * std::mem::size_of::<LaneSegment>()
            + new_max_end_prefix.capacity() * std::mem::size_of::<u32>()
            + new_span_edges.capacity() * std::mem::size_of::<CrossingEdge>()
            + new_max_target_prefix.capacity() * std::mem::size_of::<usize>();

        Ok(Self {
            handle: new_handle,
            key: new_key,
            rows: new_rows,
            max_lane,
            approx_bytes,
            metadata: new_metadata,
            segments: new_segments,
            max_end_prefix: new_max_end_prefix,
            span_edges: new_span_edges,
            max_target_prefix: new_max_target_prefix,
        })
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

    /// Returns every non-dangling edge crossing either boundary of `[start_row .. end_row)`:
    /// - all top-crossing edges (`child_row < start_row && target_row >= start_row`), and
    /// - all bottom-exiting long (`target_row - child_row > LONG_EDGE_LOOKBACK_ROWS`) or
    ///   closing (`!is_merge && from_lane != to_lane`) edges with
    ///   `start_row <= child_row < end_row && target_row >= end_row`.
    ///
    /// Uses `span_edges` and `max_target_prefix` for `O(log S + K)` queries and returns
    /// results sorted deterministically by `(child_row, target_row, from_lane, to_lane)`.
    pub fn crossing_edges_for_slice(&self, start_row: usize, end_row: usize) -> Vec<CrossingEdge> {
        let total = self.rows.len();
        let start = start_row.min(total);
        let end = end_row.min(total);
        if start >= end {
            return Vec::new();
        }

        let mut result = self.crossing_edges_at(start);

        if end < total {
            let hi = self.span_edges.partition_point(|e| e.child_row < end);
            let mut idx = hi;
            while idx > 0 {
                idx -= 1;
                if self.max_target_prefix[idx] < end {
                    break;
                }
                let edge = &self.span_edges[idx];
                if edge.child_row < start {
                    break;
                }
                if edge.target_row >= end {
                    let is_long =
                        edge.target_row.saturating_sub(edge.child_row) > LONG_EDGE_LOOKBACK_ROWS;
                    let is_closing = !edge.is_merge && edge.from_lane != edge.to_lane;
                    if is_long || is_closing {
                        result.push(edge.clone());
                    }
                }
            }
            result.sort_unstable_by_key(|e| (e.child_row, e.target_row, e.from_lane, e.to_lane));
        }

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

        let crossing_edges = self.crossing_edges_for_slice(start, end);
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

/// Allocates the next unique session handle identifier.
pub fn next_session_handle() -> String {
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
        self.insert_with_metadata(key, rows, SessionMetadata::default())
    }

    /// Stores a solved graph with unified [`SessionMetadata`].
    pub fn insert_with_metadata(
        &mut self,
        key: SessionKey,
        rows: Vec<VisualCommitRow>,
        metadata: SessionMetadata,
    ) -> Arc<SolvedGraphSession> {
        let session = SolvedGraphSession::with_metadata(next_session_handle(), key, rows, metadata);
        self.insert_session(session)
    }

    /// Stores a compact [`SolvedGraph`] directly without materializing dense
    /// per-row active-lane vectors, enforcing LRU and byte caps.
    pub fn insert_solved(
        &mut self,
        key: SessionKey,
        graph: SolvedGraph,
    ) -> Arc<SolvedGraphSession> {
        self.insert_solved_with_metadata(key, graph, SessionMetadata::default())
    }

    /// Stores a compact [`SolvedGraph`] with unified [`SessionMetadata`]
    /// directly without materializing dense per-row active-lane vectors.
    pub fn insert_solved_with_metadata(
        &mut self,
        key: SessionKey,
        graph: SolvedGraph,
        metadata: SessionMetadata,
    ) -> Arc<SolvedGraphSession> {
        let session = SolvedGraphSession::from_solved_graph_with_metadata(
            next_session_handle(),
            key,
            graph,
            metadata,
        );
        self.insert_session(session)
    }

    /// Stores a pre-built [`SolvedGraphSession`], strictly enforcing
    /// `max_sessions` and `max_bytes`. If a single session exceeds `max_bytes`,
    /// it is returned for immediate slicing without being retained in the cache.
    pub fn insert_session(&mut self, session: SolvedGraphSession) -> Arc<SolvedGraphSession> {
        let key = session.key.clone();
        // Replace stale sessions for the same repo + view so reloads never leak handles.
        self.remove_where(|e| e.key.repo_path == key.repo_path && e.key.view_key == key.view_key);

        let session = Arc::new(session);
        let incoming_bytes = session.approx_bytes;
        if incoming_bytes > self.max_bytes {
            return session;
        }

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

    /// Removes a session by handle (e.g. before an in-place incremental update
    /// so `Arc::try_unwrap` can move suffix rows without cloning).
    pub fn remove_by_handle(&mut self, handle: &str) -> Option<Arc<SolvedGraphSession>> {
        let pos = self
            .entries
            .iter()
            .position(|e| e.session.handle == handle)?;
        let evicted = self.entries.remove(pos)?;
        self.total_bytes = self
            .total_bytes
            .saturating_sub(evicted.session.approx_bytes);
        Some(evicted.session)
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

    /// Updates the stored `graph_token` (and optional `tip_ids`) for a session
    /// after a `window_unchanged` reload (same rows, moved refs) in O(1) without
    /// re-solving or cloning the row buffer.
    pub fn update_token_for_view(
        &mut self,
        repo_path: &str,
        view_key: u64,
        old_token: &str,
        new_token: Option<String>,
    ) -> Option<String> {
        self.update_token_and_tips_for_view(repo_path, view_key, old_token, new_token, None)
    }

    /// Updates `graph_token` and optionally refreshes `tip_ids` on an unshared
    /// session after a `window_unchanged` reload.
    pub fn update_token_and_tips_for_view(
        &mut self,
        repo_path: &str,
        view_key: u64,
        old_token: &str,
        new_token: Option<String>,
        new_tips: Option<Vec<String>>,
    ) -> Option<String> {
        let pos = self.entries.iter().position(|e| {
            e.key.repo_path == repo_path
                && e.key.view_key == view_key
                && e.key.graph_token.as_deref() == Some(old_token)
        })?;
        let mut entry = self.entries.remove(pos)?;
        let handle = entry.session.handle.clone();
        entry.key.graph_token = new_token.clone();
        if let Some(session_mut) = Arc::get_mut(&mut entry.session) {
            session_mut.key.graph_token = new_token;
            if let Some(tips) = new_tips {
                let old_meta = session_mut.metadata.approx_heap_bytes();
                session_mut.metadata.tip_ids = tips;
                let new_meta = session_mut.metadata.approx_heap_bytes();
                let old_bytes = session_mut.approx_bytes;
                session_mut.approx_bytes =
                    old_bytes.saturating_sub(old_meta).saturating_add(new_meta);
                self.total_bytes = self
                    .total_bytes
                    .saturating_sub(old_bytes)
                    .saturating_add(session_mut.approx_bytes);
            }
        }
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

    /// Total solved commit rows retained across all cached sessions.
    pub fn total_rows(&self) -> usize {
        self.entries.iter().map(|e| e.session.rows.len()).sum()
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

            // Independently compute every non-dangling edge crossing the top boundary
            // (`child < start && target >= start`) plus bottom-exiting long or closing edges
            // (`start <= child < expected_end && target >= expected_end`).
            let mut expected_crossing = Vec::new();
            for (child, row) in full.rows.iter().enumerate().take(expected_end) {
                for conn in &row.connections {
                    if conn.is_dangling {
                        continue;
                    }
                    let offset = conn.to_row_offset as usize;
                    let target = child + offset;
                    if target >= full.rows.len() {
                        continue;
                    }
                    let is_top_crossing = child < start && target >= start;
                    let is_bottom_exiting = child >= start
                        && target >= expected_end
                        && offset > 1
                        && (offset > LONG_EDGE_LOOKBACK_ROWS
                            || (!conn.is_merge && conn.from_lane != conn.to_lane));
                    if is_top_crossing || is_bottom_exiting {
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

    #[test]
    fn slice_emits_bottom_exiting_long_and_closing_edges_deterministically() {
        use crate::graph::LaneConnection;

        let total = 200usize;
        let mut rows: Vec<VisualCommitRow> = (0..total)
            .map(|i| VisualCommitRow {
                id: format!("{i:040x}"),
                parent_ids: if i + 1 < total {
                    vec![format!("{:040x}", i + 1)]
                } else {
                    Vec::new()
                },
                summary: format!("commit {i}"),
                author_name: "Ada".to_string(),
                author_email: "ada@example.com".to_string(),
                timestamp: 1_700_000_000 - i as i64,
                lane: 0,
                color_index: 0,
                active_lanes: vec![0],
                active_lane_colors: vec![0],
                connections: if i + 1 < total {
                    vec![LaneConnection {
                        from_lane: 0,
                        to_lane: 0,
                        to_row_offset: 1,
                        is_merge: false,
                        color_index: 0,
                        is_dangling: false,
                    }]
                } else {
                    Vec::new()
                },
                is_merge: false,
                is_root: i + 1 == total,
                is_mainline: true,
                collapsed_run: None,
                supernode: None,
            })
            .collect();

        // Top-crossing edge entering slice [20..80): row 5 -> row 110 (long merge).
        rows[5].connections.push(LaneConnection {
            from_lane: 0,
            to_lane: 1,
            to_row_offset: 105,
            is_merge: true,
            color_index: 1,
            is_dangling: false,
        });
        // Bottom-exiting long closing edge: row 30 -> row 120 (span 90 > 60).
        rows[30].connections.push(LaneConnection {
            from_lane: 2,
            to_lane: 0,
            to_row_offset: 90,
            is_merge: false,
            color_index: 2,
            is_dangling: false,
        });
        // Bottom-exiting long merge edge: row 40 -> row 130 (span 90 > 60).
        rows[40].connections.push(LaneConnection {
            from_lane: 0,
            to_lane: 3,
            to_row_offset: 90,
            is_merge: true,
            color_index: 3,
            is_dangling: false,
        });
        // Bottom-exiting short closing edge: row 70 -> row 90 (span 20 <= 60, closing).
        rows[70].connections.push(LaneConnection {
            from_lane: 4,
            to_lane: 0,
            to_row_offset: 20,
            is_merge: false,
            color_index: 4,
            is_dangling: false,
        });
        // Bottom-exiting short same-lane edge: row 72 -> row 92 (span 20 <= 60, non-closing).
        // Must NOT be emitted in crossing_edges.
        rows[72].connections.push(LaneConnection {
            from_lane: 0,
            to_lane: 0,
            to_row_offset: 20,
            is_merge: false,
            color_index: 0,
            is_dangling: false,
        });
        // Bottom-exiting short merge edge: row 74 -> row 94 (span 20 <= 60, merge).
        // Must NOT be emitted in crossing_edges.
        rows[74].connections.push(LaneConnection {
            from_lane: 0,
            to_lane: 5,
            to_row_offset: 20,
            is_merge: true,
            color_index: 5,
            is_dangling: false,
        });
        // Slice-internal closing edge: row 25 -> row 50 (stays inside [20..80)).
        // Must NOT be emitted in crossing_edges.
        rows[25].connections.push(LaneConnection {
            from_lane: 6,
            to_lane: 0,
            to_row_offset: 25,
            is_merge: false,
            color_index: 6,
            is_dangling: false,
        });

        let session = SolvedGraphSession::new(
            "gh-bottom-exit".to_string(),
            SessionKey {
                repo_path: "/r/bottom-exit".to_string(),
                view_key: 99,
                graph_token: Some("tok-be".to_string()),
            },
            rows,
        );

        let slice = session.slice(20, 60);
        assert_eq!(slice.start_row, 20);
        assert_eq!(slice.rows.len(), 60);

        let expected = vec![
            // Top-crossing long merge
            CrossingEdge {
                child_row: 5,
                target_row: 110,
                from_lane: 0,
                to_lane: 1,
                color_index: 1,
                is_merge: true,
            },
            // Top-crossing unit edge from row 19 -> row 20
            CrossingEdge {
                child_row: 19,
                target_row: 20,
                from_lane: 0,
                to_lane: 0,
                color_index: 0,
                is_merge: false,
            },
            // Bottom-exiting long closing edge
            CrossingEdge {
                child_row: 30,
                target_row: 120,
                from_lane: 2,
                to_lane: 0,
                color_index: 2,
                is_merge: false,
            },
            // Bottom-exiting long merge edge
            CrossingEdge {
                child_row: 40,
                target_row: 130,
                from_lane: 0,
                to_lane: 3,
                color_index: 3,
                is_merge: true,
            },
            // Bottom-exiting short closing edge
            CrossingEdge {
                child_row: 70,
                target_row: 90,
                from_lane: 4,
                to_lane: 0,
                color_index: 4,
                is_merge: false,
            },
        ];
        assert_eq!(slice.crossing_edges, expected);

        // Also verify start_row == 0 still emits bottom-exiting long/closing edges.
        let top_slice = session.slice(0, 60);
        assert_eq!(
            top_slice.crossing_edges,
            vec![
                CrossingEdge {
                    child_row: 5,
                    target_row: 110,
                    from_lane: 0,
                    to_lane: 1,
                    color_index: 1,
                    is_merge: true,
                },
                CrossingEdge {
                    child_row: 30,
                    target_row: 120,
                    from_lane: 2,
                    to_lane: 0,
                    color_index: 2,
                    is_merge: false,
                },
                CrossingEdge {
                    child_row: 40,
                    target_row: 130,
                    from_lane: 0,
                    to_lane: 3,
                    color_index: 3,
                    is_merge: true,
                },
            ]
        );
    }
}
