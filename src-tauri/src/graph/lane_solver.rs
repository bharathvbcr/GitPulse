use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap};
use std::sync::Arc;

/// Representation of a raw commit input to the lane solver.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RawCommitNode {
    pub id: String,
    pub parent_ids: Vec<String>,
    pub timestamp: i64,
    pub author_name: String,
    pub author_email: String,
    pub summary: String,
}

/// The parent id of a commit whose real parents are known to exist but were not
/// given: a shallow clone's boundary. The solver draws an edge to it as a
/// dangling stub (it names no row), and the row is not a root, which a commit
/// with no parent ids at all is.
pub const UNKNOWN_PARENT: &str = "";

/// A visual connection link drawn between rows.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LaneConnection {
    pub from_lane: u32,
    pub to_lane: u32,
    pub to_row_offset: u32,
    pub is_merge: bool,
    pub color_index: u32,
    /// True when the parent is not in the loaded window — history was cut off
    /// by `max_commits`, or by a filter.
    ///
    /// It exists because the alternative is a lie: with no way to say "this
    /// edge leaves the window", the only offset available is 1, and the
    /// renderer draws a line from this commit to whatever unrelated commit
    /// happens to sit on the next row. A dangling edge is drawn as a stub that
    /// stops instead.
    pub is_dangling: bool,
}

/// Calculated visual representation of a single commit row in the graph.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VisualCommitRow {
    pub id: String,
    pub parent_ids: Vec<String>,
    pub summary: String,
    pub author_name: String,
    pub author_email: String,
    pub timestamp: i64,
    pub lane: u32,
    pub color_index: u32,
    pub active_lanes: Vec<u32>,       // All lanes passing through this row
    pub active_lane_colors: Vec<u32>, // Matching color indices for active lanes
    pub connections: Vec<LaneConnection>, // Outgoing connections to parents
    pub is_merge: bool,
    pub is_root: bool,
    /// True when this commit lies on the pinned mainline — the first-parent
    /// chain the solver was asked to keep straight (see [`MainlineHint`]).
    /// Mainline rows always sit on [`MAINLINE_COLUMN`] in
    /// [`MAINLINE_COLOR`]. `default` keeps rows serialized before the field
    /// existed deserializable.
    #[serde(default)]
    pub is_mainline: bool,
}

/// The column the mainline is pinned to for the whole window.
pub const MAINLINE_COLUMN: u32 = 0;
/// The palette slot the mainline always paints in, so `main` looks the
/// same in every repository and on every reload.
pub const MAINLINE_COLOR: u32 = 0;

/// Which branch the solver keeps straight.
///
/// The solver pins ONE first-parent chain — the mainline — to column 0 for
/// the entire window, in colour 0, so `main` reads as a single vertical rail
/// however the history walk interleaved it with feature branches. The
/// anchor commit is resolved in this order:
///
/// 1. the first of `branch_tips` present in the window (local `main` before
///    `origin/main`, by caller convention). The chain is then extended
///    UPWARD through any other listed tip whose first-parent chain passes
///    through the anchor, so a remote-tracking branch that is ahead of the
///    local one continues the same rail instead of opening a second column;
/// 2. `fallback_tip` (HEAD, typically) when none of the branch tips is
///    loaded — a filtered or single-branch window;
/// 3. row 0, the newest commit in the window, when nothing was given or
///    nothing resolved. An unhinted [`LaneSolver::solve`] pins exactly this.
///
/// Extension is deliberately limited to `branch_tips`: HEAD on a feature
/// branch forked from main's tip would otherwise extend the rail through
/// the feature's commits and paint them as main.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MainlineHint {
    pub branch_tips: Vec<String>,
    pub fallback_tip: Option<String>,
}

/// Stable-column lane solver with a pinned mainline.
///
/// The graph is decomposed into **branch segments**: maximal first-parent
/// chains. A segment is born at its tip row (or at the merge row that pulls
/// it in as a second-or-later parent), and ends when its chain hits a root,
/// leaves the window, or closes into a parent another segment already owns.
///
/// Each segment holds ONE column for its ENTIRE lifetime — including the
/// rows its closing connector is still descending through and the stub row
/// under a window-cut tail. Columns are assigned by greedy interval
/// allocation in birth order (lowest free column whose previous occupant
/// has fully ended), which is optimal for interval graphs: the graph is
/// exactly as wide as its peak concurrent occupancy, never wider.
///
/// One segment is special. The **mainline** — the first-parent chain of the
/// branch named by [`MainlineHint`] — is reserved BEFORE any row is walked:
/// every commit on it is pre-claimed for segment 0, which is pinned to
/// column 0 for the whole window and painted in colour 0. Without that
/// reservation, ownership of a shared ancestor went to whichever child
/// reached it first in row order, and `git log --topo-order` routinely lists
/// a merged feature's commits above the main commits they forked from: the
/// feature claimed main's ancestor, main's own chain "closed" into the
/// feature's column, and the branch every reader orients by jogged sideways
/// at each merge. Feature chains now always close INTO the mainline column,
/// never the reverse, so main is one straight rail from its tip to the
/// bottom of the window. The mainline follows first parents strictly: a
/// window cut under a mainline merge ends the rail with a stub rather than
/// continuing it into the merged-in branch, because the rail's meaning is
/// "main's own history" and a merged branch painted in main's colour would
/// be a lie.
///
/// This is what the old greedy row-by-row allocator could not guarantee:
/// it freed a closing branch's column at the branch's own row, so a tip
/// born one row later was drawn straight through the still-descending
/// connector — the overlapping-branch artifact — and the display layer
/// papered over the holes with per-row repacking, which made every lane
/// right of a dying neighbour jog sideways. With whole-lifetime columns
/// neither failure mode can exist, and a lane index IS its final visual
/// column: no repacking layer is needed or wanted.
pub struct LaneSolver {
    palette_size: u32,
}

/// Index of the mainline segment; it is always created first.
const MAINLINE_SEGMENT: usize = 0;

/// Maximum number of prepended overlay rows accumulated before compacting
/// into a fresh contiguous base snapshot. Keeps O(1) lookup and bounds
/// overlay overhead across long streams of incremental commits.
const OVERLAY_COMPACT_THRESHOLD: usize = 2048;

/// Rows between a column's previous occupant ending and its next beginning
/// under which the two still read as one continuous line.
const ADJACENT_REUSE_ROWS: usize = 2;

/// One branch segment in virtual row coordinates (`i64`) so prefix prepends
/// shift the window by decrementing `base_coord` in O(1) without rewriting
/// every cached segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SolvedSegment {
    alloc_from: i64,
    visual_from: i64,
    last_row: i64,
    close_target: Option<i64>,
    dangling_tail: bool,
    pinned: bool,
    column: u32,
    color: u32,
}

impl SolvedSegment {
    fn from_segment(seg: &Segment) -> Self {
        Self {
            alloc_from: seg.alloc_from as i64,
            visual_from: seg.visual_from as i64,
            last_row: seg.last_row as i64,
            close_target: seg.close_target.map(|r| r as i64),
            dangling_tail: seg.dangling_tail,
            pinned: seg.pinned,
            column: seg.column,
            color: seg.color,
        }
    }
}

/// Location of a solved commit in virtual coordinates and its owning segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CommitLoc {
    coord: i64,
    segment: usize,
}

/// Cached snapshot of a solved commit graph layout, enabling O(k + touched)
/// incremental prefix-delta updates with 0.00% suffix column churn.
///
/// Why virtual coordinates and structural sharing (`Arc` + overlay):
/// A 100k-commit window holds tens of megabytes of `VisualCommitRow` strings
/// and segment metadata. Deep-cloning or shifting 100k rows on every 1–10
/// commit arrival would burn tens of milliseconds in memory copies alone.
/// Storing the base snapshot behind `Arc` in virtual `i64` row coordinates
/// lets a `k`-commit prepend shift the entire suffix by `-k` in O(1),
/// allocate columns for only the `k` new commits against the shifted
/// occupancy intervals, and patch only the suffix rows touched by extended
/// segments or tail truncation.
#[derive(Debug, Clone)]
pub struct SolvedGraphState {
    palette_size: u32,
    /// Virtual coordinate of row 0 of this snapshot.
    base_coord: i64,
    /// Virtual coordinate of row 0 of `base_rows`.
    origin_coord: i64,
    /// Number of live rows currently visible in this window.
    len: usize,
    /// Virtual coordinate of the mainline tip row (`None` if empty).
    mainline_tip_coord: Option<i64>,
    /// Next palette cursor for deterministic color assignment.
    color_cursor: usize,
    /// True if this snapshot was produced by the incremental prefix-delta
    /// path rather than a full cold/fallback solve.
    incremental: bool,
    /// Contiguous base rows from the last full solve or compaction.
    base_rows: Arc<Vec<VisualCommitRow>>,
    /// Compact 64-bit content fingerprints parallel to `base_rows`, enabling
    /// cache-friendly suffix verification without chasing 6 heap pointers per
    /// row inside `base_rows`.
    base_fingerprints: Arc<Vec<u64>>,
    /// Number of surviving rows from `base_rows` (prefix of `base_rows`).
    base_live_len: usize,
    /// Newly prepended rows sitting above `origin_coord`, newest first.
    /// `prefix_rows[i]` has virtual coordinate `base_coord + i as i64`.
    prefix_rows: Vec<VisualCommitRow>,
    /// Patched base rows keyed by virtual coordinate (`>= origin_coord`).
    patched_base_rows: HashMap<i64, VisualCommitRow>,
    /// Segments from the base solve.
    base_segments: Arc<Vec<SolvedSegment>>,
    /// Modified base segments keyed by segment id.
    seg_overrides: HashMap<usize, SolvedSegment>,
    /// Newly created prefix segments (id = `base_segments.len() + idx`).
    extra_segments: Vec<SolvedSegment>,
    /// Per-column sorted disjoint occupied virtual-coordinate intervals
    /// `(start_coord, end_coord)` inclusive from the base solve.
    base_col_occupancy: Arc<Vec<Vec<(i64, i64)>>>,
    /// Additional occupied intervals added on top of `base_col_occupancy`.
    extra_col_occupancy: HashMap<u32, Vec<(i64, i64)>>,
    /// Base commit id -> virtual coordinate and segment id.
    base_commit_index: Arc<HashMap<String, CommitLoc>>,
    /// Prefix commit id -> virtual coordinate and segment id.
    extra_commit_index: HashMap<String, CommitLoc>,
    /// Base live edges `(target_coord, source_coord)` sorted by `target_coord`,
    /// enabling O(log N + cut) dangling-stub conversion on tail truncation.
    base_edges_by_target: Arc<Vec<(i64, i64)>>,
    /// Additional live edges `(target_coord, source_coord)` from prefix rows.
    extra_edges: Vec<(i64, i64)>,
    /// Cached byte estimate for bounded cache admission (`commit_graph.rs`).
    base_estimated_bytes: usize,
}

impl SolvedGraphState {
    fn empty(palette_size: u32) -> Self {
        Self {
            palette_size,
            base_coord: 0,
            origin_coord: 0,
            len: 0,
            mainline_tip_coord: None,
            color_cursor: (MAINLINE_COLOR as usize + 1) % palette_size.max(1) as usize,
            incremental: false,
            base_rows: Arc::new(Vec::new()),
            base_fingerprints: Arc::new(Vec::new()),
            base_live_len: 0,
            prefix_rows: Vec::new(),
            patched_base_rows: HashMap::new(),
            base_segments: Arc::new(Vec::new()),
            seg_overrides: HashMap::new(),
            extra_segments: Vec::new(),
            base_col_occupancy: Arc::new(Vec::new()),
            extra_col_occupancy: HashMap::new(),
            base_commit_index: Arc::new(HashMap::new()),
            extra_commit_index: HashMap::new(),
            base_edges_by_target: Arc::new(Vec::new()),
            extra_edges: Vec::new(),
            base_estimated_bytes: std::mem::size_of::<Self>(),
        }
    }

    /// Number of commit rows in this solved window.
    pub fn len(&self) -> usize {
        self.len
    }

    /// True when this solved window contains no commits.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// True when this state was produced by the incremental prefix-delta path
    /// rather than a cold or fallback full solve.
    pub fn was_incremental(&self) -> bool {
        self.incremental
    }

    /// Returns the `VisualCommitRow` at window index `index` in O(1) without
    /// materializing the full vector.
    pub fn row(&self, index: usize) -> &VisualCommitRow {
        debug_assert!(index < self.len);
        let prefix_len = self.prefix_rows.len();
        if index < prefix_len {
            &self.prefix_rows[index]
        } else {
            let base_idx = index - prefix_len;
            if !self.patched_base_rows.is_empty() {
                let coord = self.origin_coord + base_idx as i64;
                if let Some(patched) = self.patched_base_rows.get(&coord) {
                    return patched;
                }
            }
            &self.base_rows[base_idx]
        }
    }

    /// Returns the segment id owning `commit_id` if it is present in the
    /// surviving window.
    pub fn segment_of(&self, commit_id: &str) -> Option<usize> {
        let loc = self.lookup_loc(commit_id)?;
        let cutoff = self.base_coord + self.len as i64;
        (loc.coord >= self.base_coord && loc.coord < cutoff).then_some(loc.segment)
    }

    /// Returns the number of segments tracked in this snapshot.
    pub fn segment_count(&self) -> usize {
        self.base_segments.len() + self.extra_segments.len()
    }

    /// Returns all occupied row intervals `(start_row, end_row)` (0-based in
    /// the current window, clipped to `[0, len - 1]`) for `column`.
    pub fn column_intervals(&self, column: u32) -> Vec<(usize, usize)> {
        if self.len == 0 {
            return Vec::new();
        }
        let cutoff = self.base_coord + self.len as i64;
        let mut out = Vec::new();
        let clip_push = |out: &mut Vec<(usize, usize)>, s: i64, e: i64| {
            if e < self.base_coord || s >= cutoff {
                return;
            }
            let start = (s.max(self.base_coord) - self.base_coord) as usize;
            let end = (e.min(cutoff - 1) - self.base_coord) as usize;
            out.push((start, end));
        };
        if let Some(base) = self.base_col_occupancy.get(column as usize) {
            for &(s, e) in base {
                clip_push(&mut out, s, e);
            }
        }
        if let Some(extra) = self.extra_col_occupancy.get(&column) {
            for &(s, e) in extra {
                clip_push(&mut out, s, e);
            }
        }
        out.sort_unstable();
        out
    }

    /// Materializes a `Vec<VisualCommitRow>` for IPC/rendering callers.
    pub fn to_visual_rows(&self) -> Vec<VisualCommitRow> {
        if self.prefix_rows.is_empty()
            && self.patched_base_rows.is_empty()
            && self.base_live_len == self.base_rows.len()
        {
            return (*self.base_rows).clone();
        }
        let mut out = Vec::with_capacity(self.len);
        out.extend(self.prefix_rows.iter().cloned());
        for base_idx in 0..self.base_live_len {
            let coord = self.origin_coord + base_idx as i64;
            if let Some(patched) = self.patched_base_rows.get(&coord) {
                out.push(patched.clone());
            } else {
                out.push(self.base_rows[base_idx].clone());
            }
        }
        out
    }

    /// Consumes this state and returns its `Vec<VisualCommitRow>`, avoiding
    /// any row copy when the base buffer has no other owners or overlays.
    pub fn into_rows(self) -> Vec<VisualCommitRow> {
        if self.prefix_rows.is_empty()
            && self.patched_base_rows.is_empty()
            && self.base_live_len == self.base_rows.len()
        {
            return Arc::try_unwrap(self.base_rows).unwrap_or_else(|arc| (*arc).clone());
        }
        self.to_visual_rows()
    }

    /// Estimated heap + struct memory footprint in bytes, used to enforce
    /// strict cache byte caps in `commands/commit_graph.rs`.
    pub fn estimated_bytes(&self) -> usize {
        let mut bytes = self.base_estimated_bytes;
        bytes += self
            .prefix_rows
            .iter()
            .map(estimate_row_bytes)
            .sum::<usize>();
        bytes += self
            .patched_base_rows
            .values()
            .map(|r| estimate_row_bytes(r) + std::mem::size_of::<i64>() + 16)
            .sum::<usize>();
        bytes += self.seg_overrides.len() * (std::mem::size_of::<(usize, SolvedSegment)>() + 16);
        bytes += self.extra_segments.len() * std::mem::size_of::<SolvedSegment>();
        bytes += self
            .extra_col_occupancy
            .values()
            .map(|v| v.len() * std::mem::size_of::<(i64, i64)>() + 32)
            .sum::<usize>();
        bytes += self
            .extra_commit_index
            .keys()
            .map(|k| k.capacity() + std::mem::size_of::<(String, CommitLoc)>() + 16)
            .sum::<usize>();
        bytes += self.extra_edges.len() * std::mem::size_of::<(i64, i64)>();
        bytes
    }

    fn lookup_loc(&self, commit_id: &str) -> Option<CommitLoc> {
        if commit_id.is_empty() {
            return None;
        }
        self.extra_commit_index
            .get(commit_id)
            .or_else(|| self.base_commit_index.get(commit_id))
            .copied()
    }

    fn segment(&self, seg_id: usize) -> SolvedSegment {
        if let Some(&seg) = self.seg_overrides.get(&seg_id) {
            return seg;
        }
        let base_n = self.base_segments.len();
        if seg_id < base_n {
            self.base_segments[seg_id]
        } else {
            self.extra_segments[seg_id - base_n]
        }
    }

    fn is_col_free(&self, col: u32, start: i64, end: i64) -> bool {
        if let Some(intervals) = self.base_col_occupancy.get(col as usize) {
            // Sorted disjoint intervals: find first with interval.end >= start.
            let idx = intervals.partition_point(|&(_, e)| e < start);
            if let Some(&(s, _)) = intervals.get(idx) {
                if s <= end {
                    return false;
                }
            }
        }
        if let Some(extra) = self.extra_col_occupancy.get(&col) {
            for &(s, e) in extra {
                if s <= end && start <= e {
                    return false;
                }
            }
        }
        true
    }

    /// Collects all live edges `(source_coord, target_coord)` in `self` with
    /// `source_coord < cutoff_coord && target_coord >= cutoff_coord`.
    fn edges_crossing(&self, cutoff_coord: i64) -> Vec<(i64, i64)> {
        let prev_end_coord = self.base_coord + self.len as i64;
        let mut out = Vec::new();
        let idx = self
            .base_edges_by_target
            .partition_point(|&(target, _)| target < cutoff_coord);
        for &(target, source) in &self.base_edges_by_target[idx..] {
            if target >= prev_end_coord {
                break;
            }
            if source >= self.base_coord && source < cutoff_coord {
                out.push((source, target));
            }
        }
        for &(target, source) in &self.extra_edges {
            if target >= cutoff_coord
                && target < prev_end_coord
                && source >= self.base_coord
                && source < cutoff_coord
            {
                out.push((source, target));
            }
        }
        out
    }

    /// Flattens accumulated overlays into a fresh contiguous base snapshot
    /// when `prefix_rows` grows past `OVERLAY_COMPACT_THRESHOLD`.
    fn compact(&mut self) {
        if self.prefix_rows.is_empty() && self.patched_base_rows.is_empty() {
            return;
        }
        let rows = self.to_visual_rows();
        let n = rows.len();
        let new_base = self.base_coord;
        let cutoff = new_base + n as i64;

        let total_segs = self.base_segments.len() + self.extra_segments.len();
        let mut segments = Vec::with_capacity(total_segs);
        for id in 0..total_segs {
            segments.push(self.segment(id));
        }

        let max_col = self.base_col_occupancy.len().max(
            self.extra_col_occupancy
                .keys()
                .copied()
                .max()
                .map_or(0, |c| c as usize + 1),
        );
        let mut col_occ: Vec<Vec<(i64, i64)>> = vec![Vec::new(); max_col];
        for (col, ivs) in self.base_col_occupancy.iter().enumerate() {
            for &(s, e) in ivs {
                if s < cutoff && e >= new_base {
                    col_occ[col].push((s, e));
                }
            }
        }
        for (&col, ivs) in &self.extra_col_occupancy {
            for &(s, e) in ivs {
                if s < cutoff && e >= new_base {
                    col_occ[col as usize].push((s, e));
                }
            }
        }
        for ivs in &mut col_occ {
            ivs.sort_unstable();
            merge_sorted_intervals(ivs);
        }

        let mut commit_index = HashMap::with_capacity(n);
        for (id, loc) in self.base_commit_index.iter() {
            if loc.coord >= new_base && loc.coord < cutoff {
                commit_index.insert(id.clone(), *loc);
            }
        }
        for (id, loc) in &self.extra_commit_index {
            if loc.coord >= new_base && loc.coord < cutoff {
                commit_index.insert(id.clone(), *loc);
            }
        }

        let mut edges = Vec::new();
        for &(target, source) in self.base_edges_by_target.iter() {
            if source >= new_base && target < cutoff {
                edges.push((target, source));
            }
        }
        for &(target, source) in &self.extra_edges {
            if source >= new_base && target < cutoff {
                edges.push((target, source));
            }
        }
        edges.sort_unstable_by_key(|&(target, _)| target);

        let base_fingerprints: Vec<u64> = rows.iter().map(row_fingerprint).collect();
        let base_bytes = estimate_base_bytes(&rows, &segments, &col_occ, &commit_index, &edges)
            + base_fingerprints.len() * std::mem::size_of::<u64>();

        self.origin_coord = new_base;
        self.base_live_len = n;
        self.base_rows = Arc::new(rows);
        self.base_fingerprints = Arc::new(base_fingerprints);
        self.prefix_rows.clear();
        self.patched_base_rows.clear();
        self.base_segments = Arc::new(segments);
        self.seg_overrides.clear();
        self.extra_segments.clear();
        self.base_col_occupancy = Arc::new(col_occ);
        self.extra_col_occupancy.clear();
        self.base_commit_index = Arc::new(commit_index);
        self.extra_commit_index.clear();
        self.base_edges_by_target = Arc::new(edges);
        self.extra_edges.clear();
        self.base_estimated_bytes = base_bytes;
    }
}

fn merge_sorted_intervals(ivs: &mut Vec<(i64, i64)>) {
    if ivs.len() <= 1 {
        return;
    }
    let mut write = 0;
    for read in 1..ivs.len() {
        let (s, e) = ivs[read];
        if s <= ivs[write].1.saturating_add(1) {
            ivs[write].1 = ivs[write].1.max(e);
        } else {
            write += 1;
            ivs[write] = (s, e);
        }
    }
    ivs.truncate(write + 1);
}

fn estimate_row_bytes(row: &VisualCommitRow) -> usize {
    std::mem::size_of::<VisualCommitRow>()
        + row.id.capacity()
        + row.summary.capacity()
        + row.author_name.capacity()
        + row.author_email.capacity()
        + row
            .parent_ids
            .iter()
            .map(|p| std::mem::size_of::<String>() + p.capacity())
            .sum::<usize>()
        + row.active_lanes.capacity() * std::mem::size_of::<u32>()
        + row.active_lane_colors.capacity() * std::mem::size_of::<u32>()
        + row.connections.capacity() * std::mem::size_of::<LaneConnection>()
}

fn estimate_base_bytes(
    rows: &[VisualCommitRow],
    segments: &[SolvedSegment],
    col_occ: &[Vec<(i64, i64)>],
    commit_index: &HashMap<String, CommitLoc>,
    edges: &[(i64, i64)],
) -> usize {
    let rows_bytes: usize = rows.iter().map(estimate_row_bytes).sum();
    let segs_bytes = segments.len() * std::mem::size_of::<SolvedSegment>();
    let occ_bytes: usize = col_occ
        .iter()
        .map(|v| {
            std::mem::size_of::<Vec<(i64, i64)>>()
                + v.capacity() * std::mem::size_of::<(i64, i64)>()
        })
        .sum();
    let idx_bytes: usize = commit_index
        .keys()
        .map(|k| k.capacity() + std::mem::size_of::<(String, CommitLoc)>() + 16)
        .sum();
    let edges_bytes = edges.len() * std::mem::size_of::<(i64, i64)>();
    std::mem::size_of::<SolvedGraphState>()
        + rows_bytes
        + segs_bytes
        + occ_bytes
        + idx_bytes
        + edges_bytes
}

fn commit_matches_row(commit: &RawCommitNode, row: &VisualCommitRow) -> bool {
    commit.timestamp == row.timestamp
        && commit.id == row.id
        && commit.parent_ids == row.parent_ids
        && commit.summary == row.summary
        && commit.author_name == row.author_name
        && commit.author_email == row.author_email
}

#[inline]
fn fp_mix_u64(state: u64, value: u64) -> u64 {
    state.wrapping_mul(0x517cc1b727220a95).wrapping_add(value) ^ (value >> 32)
}

#[inline]
fn fp_mix_bytes(mut state: u64, bytes: &[u8]) -> u64 {
    state = fp_mix_u64(state, bytes.len() as u64);
    let mut chunks = bytes.chunks_exact(8);
    for chunk in &mut chunks {
        let word = u64::from_le_bytes(chunk.try_into().unwrap());
        state = fp_mix_u64(state, word);
    }
    let rem = chunks.remainder();
    if !rem.is_empty() {
        let mut buf = [0u8; 8];
        buf[..rem.len()].copy_from_slice(rem);
        state = fp_mix_u64(state, u64::from_le_bytes(buf));
    }
    state
}

#[inline]
fn commit_fields_fingerprint(
    timestamp: i64,
    id: &str,
    parent_ids: &[String],
    summary: &str,
    author_name: &str,
    author_email: &str,
) -> u64 {
    let mut h = fp_mix_u64(0x9e3779b97f4a7c15, timestamp as u64);
    h = fp_mix_bytes(h, id.as_bytes());
    h = fp_mix_u64(h, parent_ids.len() as u64);
    for p in parent_ids {
        h = fp_mix_bytes(h, p.as_bytes());
    }
    h = fp_mix_bytes(h, summary.as_bytes());
    h = fp_mix_bytes(h, author_name.as_bytes());
    h = fp_mix_bytes(h, author_email.as_bytes());
    h
}

#[inline]
fn commit_fingerprint(commit: &RawCommitNode) -> u64 {
    commit_fields_fingerprint(
        commit.timestamp,
        &commit.id,
        &commit.parent_ids,
        &commit.summary,
        &commit.author_name,
        &commit.author_email,
    )
}

#[inline]
fn row_fingerprint(row: &VisualCommitRow) -> u64 {
    commit_fields_fingerprint(
        row.timestamp,
        &row.id,
        &row.parent_ids,
        &row.summary,
        &row.author_name,
        &row.author_email,
    )
}

fn insert_active_lane(row: &mut VisualCommitRow, column: u32, color: u32) {
    match row.active_lanes.binary_search(&column) {
        Ok(_) => {}
        Err(pos) => {
            row.active_lanes.insert(pos, column);
            row.active_lane_colors.insert(pos, color);
        }
    }
}

fn remove_active_lane(row: &mut VisualCommitRow, column: u32) {
    if column == row.lane {
        return;
    }
    if let Ok(pos) = row.active_lanes.binary_search(&column) {
        row.active_lanes.remove(pos);
        row.active_lane_colors.remove(pos);
    }
}

/// One branch segment: a maximal first-parent chain and the column
/// reservation that carries it.
struct Segment {
    /// Row where the column reservation begins: the tip row, or the merge
    /// row that spawned this segment as a second-or-later parent.
    alloc_from: usize,
    /// First row on which the column appears in `active_lanes`. Equal to
    /// `alloc_from` for tips; the row below the merge for spawned segments
    /// (the merge row itself shows only the peeling connector).
    visual_from: usize,
    /// Row of the segment's last own commit. Updated as members join.
    last_row: usize,
    /// Row of the parent this segment closes into when it ends by merging
    /// into a column another segment owns; the closing connector keeps this
    /// segment's column busy down to that row.
    close_target: Option<usize>,
    /// The segment's last commit carries a dangling edge, whose fading stub
    /// protrudes into the row below; pad the reservation so a later tip
    /// cannot be drawn under the stub.
    dangling_tail: bool,
    /// The mainline: its column is reserved for the whole window, so no
    /// other branch is ever drawn on it — above the mainline's tip, below
    /// its root, or in any hole between its commits.
    pinned: bool,
    column: u32,
    color: u32,
}

impl Segment {
    fn new(alloc_from: usize, visual_from: usize, last_row: usize) -> Self {
        Self {
            alloc_from,
            visual_from,
            last_row,
            close_target: None,
            dangling_tail: false,
            pinned: false,
            column: 0,
            color: 0,
        }
    }

    /// Last row this segment's column reservation covers; `window_end` is
    /// the window's final row index.
    fn alloc_until(&self, window_end: usize) -> usize {
        if self.pinned {
            return window_end;
        }
        let mut until = self.last_row;
        if let Some(target) = self.close_target {
            until = until.max(target);
        }
        if self.dangling_tail {
            until = until.max(self.last_row.saturating_add(1));
        }
        until
    }
}

/// One outgoing edge, resolved during the segment pass and emitted later
/// once columns and colors exist.
enum ConnSpec {
    /// Empty id, out-of-window parent, or malformed (at-or-above) parent:
    /// a fading stub on the child's own lane, never a line into a real row.
    Dangling,
    /// Live edge into `segment`'s column, landing on `target_row`.
    Edge { segment: usize, target_row: usize },
}

/// Rows of the first-parent chain starting at `from`, tip first, strictly
/// descending in row order. Stops at a root, at a parent outside the window,
/// and at a malformed parent sitting at or above the current row — the same
/// three cases the segment pass turns into dangling stubs.
fn first_parent_chain(
    commits: &[RawCommitNode],
    row_of: &HashMap<&str, usize>,
    from: usize,
) -> Vec<usize> {
    let mut chain = vec![from];
    let mut current = from;
    while let Some(parent) = commits[current].parent_ids.first() {
        if parent.is_empty() {
            break;
        }
        match row_of.get(parent.as_str()) {
            Some(&row) if row > current => {
                chain.push(row);
                current = row;
            }
            _ => break,
        }
    }
    chain
}

/// Resolves the mainline for a non-empty window per [`MainlineHint`]: the
/// rows of the pinned chain, tip first.
fn mainline_chain(
    commits: &[RawCommitNode],
    row_of: &HashMap<&str, usize>,
    hint: &MainlineHint,
) -> Vec<usize> {
    debug_assert!(!commits.is_empty());
    let row_for = |id: &str| -> Option<usize> {
        if id.is_empty() {
            None
        } else {
            row_of.get(id).copied()
        }
    };
    let anchor = hint
        .branch_tips
        .iter()
        .find_map(|id| row_for(id))
        .or_else(|| hint.fallback_tip.as_deref().and_then(row_for));
    let Some(anchor) = anchor else {
        return first_parent_chain(commits, row_of, 0);
    };
    // Extend upward through same-branch tips that are ahead of the anchor:
    // a remote-tracking branch not yet pulled continues the same rail. Each
    // extension moves the tip strictly upward, so the loop terminates.
    let mut tip = anchor;
    let mut extended = true;
    while extended {
        extended = false;
        for id in &hint.branch_tips {
            let Some(row) = row_for(id) else {
                continue;
            };
            if row < tip && first_parent_chain(commits, row_of, row).contains(&tip) {
                tip = row;
                extended = true;
            }
        }
    }
    first_parent_chain(commits, row_of, tip)
}

/// The ids of the chain [`LaneSolver::solve_with_mainline`] pins for
/// `commits` under `hint`, tip first (empty for an empty window).
///
/// Callers that thin the window AFTER deciding the hint (server-side commit
/// filters) use it to re-anchor on the chain's first survivor, so the
/// filtered graph keeps the same branch straight as the unfiltered one.
pub fn mainline_chain_ids(commits: &[RawCommitNode], hint: &MainlineHint) -> Vec<String> {
    if commits.is_empty() {
        return Vec::new();
    }
    let mut row_of: HashMap<&str, usize> = HashMap::with_capacity(commits.len());
    for (i, commit) in commits.iter().enumerate() {
        row_of.entry(commit.id.as_str()).or_insert(i);
    }
    mainline_chain(commits, &row_of, hint)
        .into_iter()
        .map(|row| commits[row].id.clone())
        .collect()
}

impl LaneSolver {
    pub fn new(palette_size: u32) -> Self {
        Self {
            palette_size: if palette_size > 0 { palette_size } else { 12 },
        }
    }

    /// Solves the visual DAG layout for a topologically sorted list of
    /// commits, pinning the newest commit's first-parent chain as the
    /// mainline (an empty [`MainlineHint`]).
    pub fn solve(&mut self, commits: &[RawCommitNode]) -> Vec<VisualCommitRow> {
        self.solve_with_mainline(commits, &MainlineHint::default())
    }

    /// Solves the visual DAG layout for a topologically sorted list of
    /// commits, keeping the branch described by `hint` straight on column 0.
    pub fn solve_with_mainline(
        &mut self,
        commits: &[RawCommitNode],
        hint: &MainlineHint,
    ) -> Vec<VisualCommitRow> {
        self.solve_with_state(commits, hint).into_rows()
    }

    /// Solves the visual DAG layout and returns a [`SolvedGraphState`]
    /// snapshot that can be cached and updated incrementally via
    /// [`LaneSolver::solve_incremental`].
    pub fn solve_with_state(
        &mut self,
        commits: &[RawCommitNode],
        hint: &MainlineHint,
    ) -> SolvedGraphState {
        let n = commits.len();
        if n == 0 {
            return SolvedGraphState::empty(self.palette_size);
        }
        let window_end = n - 1;

        // First occurrence wins: a later duplicate id is corrupt input and
        // must not steal endpoints from the earlier row.
        let mut row_of: HashMap<&str, usize> = HashMap::with_capacity(n);
        for (idx, commit) in commits.iter().enumerate() {
            if commit.id.is_empty() {
                continue;
            }
            row_of.entry(commit.id.as_str()).or_insert(idx);
        }

        // ---- Pass 0: reserve the mainline. ------------------------------
        // Every commit on the pinned chain is claimed for segment 0 before
        // any row is walked, so no feature chain reaching a main ancestor
        // first in row order can take ownership of it.
        let mut segments: Vec<Segment> = Vec::new();
        // Parent id -> segment that reserved it. A reservation exists only
        // for ids whose first occurrence lies strictly below the reserving
        // row (or, for the mainline, on the pre-claimed chain itself), so it
        // is always consumed exactly at that first occurrence.
        let mut pending: HashMap<&str, usize> = HashMap::new();
        {
            let chain = mainline_chain(commits, &row_of, hint);
            let tip = chain[0];
            let mut mainline = Segment::new(0, tip, tip);
            mainline.pinned = true;
            segments.push(mainline);
            debug_assert_eq!(segments.len() - 1, MAINLINE_SEGMENT);
            for &row in &chain {
                pending.insert(commits[row].id.as_str(), MAINLINE_SEGMENT);
            }
        }

        // ---- Pass 1: build segments and per-row connection specs. -------
        let mut seg_of_row: Vec<usize> = vec![0; n];
        let mut conn_specs: Vec<Vec<ConnSpec>> = Vec::with_capacity(n);

        for (i, commit) in commits.iter().enumerate() {
            let seg_id = match pending.remove(commit.id.as_str()) {
                Some(seg) => seg,
                None => {
                    segments.push(Segment::new(i, i, i));
                    segments.len() - 1
                }
            };
            seg_of_row[i] = seg_id;
            segments[seg_id].last_row = i;

            // Does this segment's chain continue below this commit? Set by a
            // live first parent (continuation or close); when the first
            // parent is dead (empty / ghost / malformed), the first unowned
            // merged-in parent inherits the column instead, so a merge whose
            // mainline left the window still draws compactly straight down.
            // The mainline itself never inherits: its rail means "main's own
            // first-parent history", so it ends with a stub instead.
            let mut continues_below = false;

            let mut specs = Vec::with_capacity(commit.parent_ids.len());
            for (k, parent_id) in commit.parent_ids.iter().enumerate() {
                let target_row = if parent_id.is_empty() {
                    None
                } else {
                    row_of.get(parent_id.as_str()).copied().filter(|&r| r > i)
                };
                let Some(parent_row) = target_row else {
                    specs.push(ConnSpec::Dangling);
                    continue;
                };

                if k == 0 {
                    match pending.get(parent_id.as_str()) {
                        Some(&owner) if owner != seg_id => {
                            // Another segment already reserved this parent:
                            // this chain ends here and its connector descends
                            // to the owner's row, keeping the column busy
                            // until then.
                            specs.push(ConnSpec::Edge {
                                segment: owner,
                                target_row: parent_row,
                            });
                            let seg = &mut segments[seg_id];
                            seg.close_target =
                                Some(seg.close_target.map_or(parent_row, |existing: usize| {
                                    existing.max(parent_row)
                                }));
                        }
                        Some(_) => {
                            // Pre-claimed by this very segment (the mainline
                            // chain): straight continuation, nothing to
                            // reserve.
                            specs.push(ConnSpec::Edge {
                                segment: seg_id,
                                target_row: parent_row,
                            });
                        }
                        None => {
                            pending.insert(parent_id.as_str(), seg_id);
                            specs.push(ConnSpec::Edge {
                                segment: seg_id,
                                target_row: parent_row,
                            });
                        }
                    }
                    continues_below = true;
                } else if let Some(&owner) = pending.get(parent_id.as_str()) {
                    specs.push(ConnSpec::Edge {
                        segment: owner,
                        target_row: parent_row,
                    });
                } else if !continues_below && seg_id != MAINLINE_SEGMENT {
                    // Dead first parent: this live merged-in parent continues
                    // the segment in place, straight down the same column.
                    pending.insert(parent_id.as_str(), seg_id);
                    specs.push(ConnSpec::Edge {
                        segment: seg_id,
                        target_row: parent_row,
                    });
                    continues_below = true;
                } else {
                    // A genuinely new branch peels off this merge: born at
                    // the merge row (the connector occupies its column from
                    // here), visible in active_lanes from the row below.
                    segments.push(Segment::new(i, i + 1, parent_row));
                    let spawned = segments.len() - 1;
                    pending.insert(parent_id.as_str(), spawned);
                    specs.push(ConnSpec::Edge {
                        segment: spawned,
                        target_row: parent_row,
                    });
                }
            }
            conn_specs.push(specs);
        }
        debug_assert!(
            pending.is_empty(),
            "every reservation targets an in-window row and must be consumed"
        );

        // Stub padding: a dangling edge on a segment's LAST commit protrudes
        // into the row below; keep the column reserved for it.
        for (i, specs) in conn_specs.iter().enumerate() {
            if specs.iter().any(|s| matches!(s, ConnSpec::Dangling)) {
                let seg = &mut segments[seg_of_row[i]];
                if seg.last_row == i {
                    seg.dangling_tail = true;
                }
            }
        }

        // ---- Pass 2: interval column allocation + colors. ---------------
        // Segments were created in nondecreasing `alloc_from` order (the
        // mainline at row 0, tips at their own row, spawns at their merge
        // row), so creation order IS the sweep order. Lowest-free-column
        // greedy over intervals is optimal: width == maximum number of
        // concurrently reserved columns, the mainline's whole-window
        // reservation included. The mainline is swept first from row 0, so
        // it takes column 0 and — reserved to the window's end — keeps it.
        let mut width: u32 = 0;
        let mut col_occupancy: Vec<Vec<(i64, i64)>> = Vec::new();
        {
            let mut free: BTreeSet<u32> = BTreeSet::new();
            let mut busy: BinaryHeap<Reverse<(usize, u32)>> = BinaryHeap::new();
            for seg in segments.iter_mut() {
                let start = seg.alloc_from;
                while let Some(&Reverse((until, column))) = busy.peek() {
                    if until < start {
                        busy.pop();
                        free.insert(column);
                    } else {
                        break;
                    }
                }
                let column = match free.iter().next().copied() {
                    Some(c) => {
                        free.remove(&c);
                        c
                    }
                    None => {
                        width += 1;
                        col_occupancy.push(Vec::new());
                        width - 1
                    }
                };
                seg.column = column;
                let until = seg.alloc_until(window_end);
                col_occupancy[column as usize].push((start as i64, until as i64));
                busy.push(Reverse((until, column)));
            }
        }
        debug_assert_eq!(segments[MAINLINE_SEGMENT].column, MAINLINE_COLUMN);

        // Colors rotate through the palette, never handing a live neighbour's
        // color to a new segment while a free one remains: two same-colored
        // lanes crossing is exactly the case a reader cannot untangle. A
        // recycled column's next occupant additionally avoids its previous
        // occupant's color while the two are visually adjacent — same
        // column, same color, a row or two apart reads as ONE continuous
        // branch, which is a lie. When more segments overlap than the
        // palette has entries, the cursor's color is taken — a
        // deterministic, unavoidable collision. The mainline is swept first
        // with the cursor at MAINLINE_COLOR, so it always paints in that
        // slot and holds it for the whole window.
        let mut final_cursor: usize;
        {
            let palette = self.palette_size as usize;
            let mut in_use = vec![0u32; palette];
            let mut expiry: BinaryHeap<Reverse<(usize, u32)>> = BinaryHeap::new();
            let mut cursor: usize = MAINLINE_COLOR as usize;
            // Per column: (alloc_until, color) of its latest occupant so far.
            // Allocation order is start order, so this IS the predecessor.
            let mut column_history: Vec<Option<(usize, u32)>> = vec![None; width as usize];
            for seg in segments.iter_mut() {
                let start = seg.alloc_from;
                while let Some(&Reverse((until, color))) = expiry.peek() {
                    if until < start {
                        expiry.pop();
                        in_use[color as usize] = in_use[color as usize].saturating_sub(1);
                    } else {
                        break;
                    }
                }
                let avoid = column_history[seg.column as usize].and_then(|(until, color)| {
                    (start <= until.saturating_add(ADJACENT_REUSE_ROWS)).then_some(color)
                });
                let mut chosen = (cursor % palette) as u32;
                let mut found = false;
                for step in 0..palette {
                    let candidate = (cursor + step) % palette;
                    if in_use[candidate] == 0 && avoid != Some(candidate as u32) {
                        chosen = candidate as u32;
                        found = true;
                        break;
                    }
                }
                if !found {
                    // Every non-adjacent color is live: the predecessor's
                    // color beats colliding with a concurrently visible lane.
                    for step in 0..palette {
                        let candidate = (cursor + step) % palette;
                        if in_use[candidate] == 0 {
                            chosen = candidate as u32;
                            break;
                        }
                    }
                }
                seg.color = chosen;
                cursor = (chosen as usize + 1) % palette;
                in_use[chosen as usize] += 1;
                let until = seg.alloc_until(window_end);
                expiry.push(Reverse((until, chosen)));
                column_history[seg.column as usize] = Some((until, chosen));
            }
            final_cursor = cursor;
        }
        debug_assert_eq!(
            segments[MAINLINE_SEGMENT].color,
            MAINLINE_COLOR % self.palette_size
        );
        if final_cursor == (MAINLINE_COLOR % self.palette_size) as usize && self.palette_size > 1 {
            final_cursor = (final_cursor + 1) % self.palette_size as usize;
        }

        // ---- Pass 3: emit rows + snapshot metadata. ----------------------
        // Sweep the visual spans so each row snapshots exactly the columns
        // occupied by a node, a pass-through, or a pending reservation —
        // sorted ascending by construction (BTreeMap keys).
        let mut starts_at: Vec<Vec<usize>> = vec![Vec::new(); n + 1];
        let mut ends_before: Vec<Vec<usize>> = vec![Vec::new(); n + 1];
        for (s, seg) in segments.iter().enumerate() {
            starts_at[seg.visual_from.min(n)].push(s);
            ends_before[(seg.last_row + 1).min(n)].push(s);
        }

        let mut active: BTreeMap<u32, u32> = BTreeMap::new(); // column -> color
        let mut visual_rows = Vec::with_capacity(n);
        let mut commit_index: HashMap<String, CommitLoc> = HashMap::with_capacity(n);
        let mut edges_by_target: Vec<(i64, i64)> = Vec::with_capacity(n);

        for (i, commit) in commits.iter().enumerate() {
            for &s in &ends_before[i] {
                active.remove(&segments[s].column);
            }
            for &s in &starts_at[i] {
                active.insert(segments[s].column, segments[s].color);
            }

            let seg = &segments[seg_of_row[i]];
            let lane = seg.column;
            let color = seg.color;

            if !commit.id.is_empty() {
                commit_index.entry(commit.id.clone()).or_insert(CommitLoc {
                    coord: i as i64,
                    segment: seg_of_row[i],
                });
            }

            let mut active_lanes = Vec::with_capacity(active.len());
            let mut active_lane_colors = Vec::with_capacity(active.len());
            for (&column, &lane_color) in active.iter() {
                active_lanes.push(column);
                active_lane_colors.push(lane_color);
            }

            let connections = conn_specs[i]
                .iter()
                .enumerate()
                .map(|(k, spec)| match spec {
                    ConnSpec::Dangling => LaneConnection {
                        from_lane: lane,
                        to_lane: lane,
                        to_row_offset: 1,
                        is_merge: k > 0,
                        color_index: color,
                        is_dangling: true,
                    },
                    ConnSpec::Edge {
                        segment,
                        target_row,
                    } => {
                        edges_by_target.push((*target_row as i64, i as i64));
                        LaneConnection {
                            from_lane: lane,
                            to_lane: segments[*segment].column,
                            to_row_offset: (target_row - i) as u32,
                            is_merge: k > 0,
                            // First-parent edges carry their row's color (the
                            // branch keeps its color while it descends, even
                            // into a merge point); merged-in edges carry the
                            // merged branch's color, so the peel reads as that
                            // branch arriving.
                            color_index: if k == 0 {
                                color
                            } else {
                                segments[*segment].color
                            },
                            is_dangling: false,
                        }
                    }
                })
                .collect();

            visual_rows.push(VisualCommitRow {
                id: commit.id.clone(),
                parent_ids: commit.parent_ids.clone(),
                summary: commit.summary.clone(),
                author_name: commit.author_name.clone(),
                author_email: commit.author_email.clone(),
                timestamp: commit.timestamp,
                lane,
                color_index: color,
                active_lanes,
                active_lane_colors,
                connections,
                is_merge: commit.parent_ids.len() > 1,
                is_root: commit.parent_ids.is_empty(),
                is_mainline: seg_of_row[i] == MAINLINE_SEGMENT,
            });
        }

        edges_by_target.sort_unstable_by_key(|&(target, _)| target);
        let solved_segments: Vec<SolvedSegment> =
            segments.iter().map(SolvedSegment::from_segment).collect();
        let mainline_tip_coord = Some(solved_segments[MAINLINE_SEGMENT].visual_from);
        let base_fingerprints: Vec<u64> = commits.iter().map(commit_fingerprint).collect();
        let base_bytes = estimate_base_bytes(
            &visual_rows,
            &solved_segments,
            &col_occupancy,
            &commit_index,
            &edges_by_target,
        ) + base_fingerprints.len() * std::mem::size_of::<u64>();

        SolvedGraphState {
            palette_size: self.palette_size,
            base_coord: 0,
            origin_coord: 0,
            len: n,
            mainline_tip_coord,
            color_cursor: final_cursor,
            incremental: false,
            base_rows: Arc::new(visual_rows),
            base_fingerprints: Arc::new(base_fingerprints),
            base_live_len: n,
            prefix_rows: Vec::new(),
            patched_base_rows: HashMap::new(),
            base_segments: Arc::new(solved_segments),
            seg_overrides: HashMap::new(),
            extra_segments: Vec::new(),
            base_col_occupancy: Arc::new(col_occupancy),
            extra_col_occupancy: HashMap::new(),
            base_commit_index: Arc::new(commit_index),
            extra_commit_index: HashMap::new(),
            base_edges_by_target: Arc::new(edges_by_target),
            extra_edges: Vec::new(),
            base_estimated_bytes: base_bytes,
        }
    }

    /// Incrementally updates a previously solved [`SolvedGraphState`] when
    /// `commits` is a pure prefix prepend of `k` commits on top of `prev`
    /// (with optional tail truncation at `max_commits`) and a compatible
    /// mainline anchor.
    ///
    /// On a compatible prefix prepend:
    /// - Every surviving suffix commit keeps its exact column and color
    ///   (0.00% suffix churn).
    /// - Cached row coordinates shift by `k` in O(1) via `base_coord`.
    /// - Only `commits[0..k]` are segmented and column-allocated against the
    ///   shifted occupancy map.
    /// - `active_lanes` / `active_lane_colors` are updated only on prefix rows
    ///   and suffix rows spanned by extended segments, prefix merge peels, or
    ///   truncated tails.
    /// - Edges cut off by tail truncation are converted into `Dangling` stubs.
    ///
    /// Whenever history was rewritten, amended, rebased, filtered, expanded at
    /// the tail, or had its mainline anchor switched, falls back cleanly to a
    /// full pre-reserved anchored re-solve ([`LaneSolver::solve_with_state`]).
    pub fn solve_incremental(
        &mut self,
        prev: &SolvedGraphState,
        commits: &[RawCommitNode],
        hint: &MainlineHint,
    ) -> SolvedGraphState {
        let n = commits.len();
        if n == 0 {
            return SolvedGraphState::empty(self.palette_size);
        }
        if prev.is_empty() || prev.palette_size != self.palette_size {
            return self.solve_with_state(commits, hint);
        }

        // ---- 1. Prefix-delta detection. ----------------------------------
        let prev_first_id = prev.row(0).id.as_str();
        if prev_first_id.is_empty() {
            return self.solve_with_state(commits, hint);
        }
        let Some(k) = commits.iter().position(|c| c.id == prev_first_id) else {
            return self.solve_with_state(commits, hint);
        };
        let overlap = n - k;
        if overlap == 0 || overlap > prev.len {
            return self.solve_with_state(commits, hint);
        }
        let truncated = prev.len - overlap;

        // Verify every surviving suffix commit matches `prev[0..overlap]`
        // field-for-field so rebases, amends, and replace refs trigger fallback.
        let prefix_overlap = prev.prefix_rows.len().min(overlap);
        for j in 0..prefix_overlap {
            if !commit_matches_row(&commits[k + j], &prev.prefix_rows[j]) {
                return self.solve_with_state(commits, hint);
            }
        }
        let base_overlap = overlap - prefix_overlap;
        if base_overlap > 0 {
            let suffix_commits = &commits[k + prefix_overlap..k + overlap];
            let base_fps = &prev.base_fingerprints[..base_overlap];
            if !commit_matches_row(&suffix_commits[0], prev.row(prefix_overlap))
                || !commit_matches_row(&suffix_commits[base_overlap - 1], prev.row(overlap - 1))
            {
                return self.solve_with_state(commits, hint);
            }
            let suffix_ok = if base_overlap >= 4096 {
                suffix_commits
                    .par_chunks(2048)
                    .zip(base_fps.par_chunks(2048))
                    .all(|(c_chunk, fp_chunk)| {
                        c_chunk
                            .iter()
                            .zip(fp_chunk.iter())
                            .all(|(c, &fp)| commit_fingerprint(c) == fp)
                    })
            } else {
                suffix_commits
                    .iter()
                    .zip(base_fps.iter())
                    .all(|(c, &fp)| commit_fingerprint(c) == fp)
            };
            if !suffix_ok {
                return self.solve_with_state(commits, hint);
            }
        }

        let new_base_coord = prev.base_coord - k as i64;
        let cutoff_coord = prev.base_coord + overlap as i64;
        let window_end_coord = new_base_coord + (n - 1) as i64;

        // Index the prefix commits; reject empty or duplicate IDs that would
        // violate first-occurrence-wins semantics against the suffix.
        let mut prefix_row_of: HashMap<&str, usize> = HashMap::with_capacity(k);
        for (i, commit) in commits.iter().take(k).enumerate() {
            if commit.id.is_empty() {
                return self.solve_with_state(commits, hint);
            }
            if prefix_row_of.insert(commit.id.as_str(), i).is_some() {
                return self.solve_with_state(commits, hint);
            }
            if let Some(loc) = prev.lookup_loc(commit.id.as_str()) {
                if loc.coord >= prev.base_coord && loc.coord < cutoff_coord {
                    return self.solve_with_state(commits, hint);
                }
            }
        }

        // ---- 2. Mainline anchor compatibility & extension check. ---------
        let Some(prev_ml_tip_coord) = prev.mainline_tip_coord else {
            return self.solve_with_state(commits, hint);
        };
        if prev_ml_tip_coord < prev.base_coord || prev_ml_tip_coord >= cutoff_coord {
            return self.solve_with_state(commits, hint);
        }
        let prev_ml_tip_row = (prev_ml_tip_coord - new_base_coord) as usize;

        let row_for = |id: &str| -> Option<usize> {
            if id.is_empty() {
                return None;
            }
            if let Some(&r) = prefix_row_of.get(id) {
                return Some(r);
            }
            let loc = prev.lookup_loc(id)?;
            if loc.coord >= prev.base_coord && loc.coord < cutoff_coord {
                Some((loc.coord - new_base_coord) as usize)
            } else {
                None
            }
        };

        let anchor = hint
            .branch_tips
            .iter()
            .find_map(|id| row_for(id))
            .or_else(|| hint.fallback_tip.as_deref().and_then(&row_for))
            .unwrap_or(0);

        let chain_reaches = |start: usize, target: usize| -> bool {
            let mut cur = start;
            while cur < target {
                let Some(parent) = commits[cur].parent_ids.first() else {
                    return false;
                };
                match row_for(parent) {
                    Some(next) if next > cur => {
                        if next == target {
                            return true;
                        }
                        cur = next;
                    }
                    _ => return false,
                }
            }
            cur == target
        };

        let mut tip = anchor;
        let mut extended = true;
        while extended {
            extended = false;
            for id in &hint.branch_tips {
                let Some(row) = row_for(id) else {
                    continue;
                };
                if row < tip && chain_reaches(row, tip) {
                    tip = row;
                    extended = true;
                }
            }
        }

        let mut prefix_mainline_rows: Vec<usize> = Vec::new();
        if tip == prev_ml_tip_row {
            // Same mainline tip as previous snapshot.
        } else if tip < k {
            // Check whether `tip`'s first-parent chain through the prefix
            // lands directly on `prev`'s mainline tip.
            let mut cur = tip;
            prefix_mainline_rows.push(cur);
            loop {
                let Some(parent) = commits[cur].parent_ids.first() else {
                    return self.solve_with_state(commits, hint);
                };
                match row_for(parent) {
                    Some(next) if next > cur && next < k => {
                        prefix_mainline_rows.push(next);
                        cur = next;
                    }
                    Some(next) if next == prev_ml_tip_row => {
                        break;
                    }
                    _ => return self.solve_with_state(commits, hint),
                }
            }
        } else {
            return self.solve_with_state(commits, hint);
        }

        // Fast path: identical window and mainline.
        if k == 0 && truncated == 0 {
            let mut state = prev.clone();
            state.incremental = true;
            return state;
        }

        // ---- 3. Clone lightweight shell & apply tail truncation. ---------
        let surviving_prev_prefix = prev.prefix_rows.len().min(overlap);
        let surviving_base_len = overlap - surviving_prev_prefix;
        let mut surviving_prefix_rows: Vec<VisualCommitRow> =
            prev.prefix_rows[..surviving_prev_prefix].to_vec();
        let mut patched_base_rows = prev.patched_base_rows.clone();
        if truncated > 0 {
            patched_base_rows.retain(|&coord, _| coord < cutoff_coord);
        }

        let mut state = SolvedGraphState {
            palette_size: prev.palette_size,
            base_coord: new_base_coord,
            origin_coord: prev.origin_coord,
            len: n,
            mainline_tip_coord: prev.mainline_tip_coord,
            color_cursor: prev.color_cursor,
            incremental: true,
            base_rows: Arc::clone(&prev.base_rows),
            base_fingerprints: Arc::clone(&prev.base_fingerprints),
            base_live_len: surviving_base_len,
            prefix_rows: Vec::new(),
            patched_base_rows,
            base_segments: Arc::clone(&prev.base_segments),
            seg_overrides: prev.seg_overrides.clone(),
            extra_segments: prev.extra_segments.clone(),
            base_col_occupancy: Arc::clone(&prev.base_col_occupancy),
            extra_col_occupancy: prev.extra_col_occupancy.clone(),
            base_commit_index: Arc::clone(&prev.base_commit_index),
            extra_commit_index: prev.extra_commit_index.clone(),
            base_edges_by_target: Arc::clone(&prev.base_edges_by_target),
            extra_edges: prev.extra_edges.clone(),
            base_estimated_bytes: prev.base_estimated_bytes,
        };

        // Helper to get a mutable reference to any surviving suffix row by its
        // virtual coordinate `coord` (`prev.base_coord <= coord < cutoff_coord`).
        let prev_base_coord = prev.base_coord;
        let origin_coord = state.origin_coord;
        fn get_suffix_row_mut<'a>(
            coord: i64,
            prev_base_coord: i64,
            origin_coord: i64,
            surviving_prefix: &'a mut [VisualCommitRow],
            patched_base: &'a mut HashMap<i64, VisualCommitRow>,
            base_rows: &[VisualCommitRow],
        ) -> &'a mut VisualCommitRow {
            if coord < origin_coord {
                let idx = (coord - prev_base_coord) as usize;
                &mut surviving_prefix[idx]
            } else {
                let base_idx = (coord - origin_coord) as usize;
                patched_base
                    .entry(coord)
                    .or_insert_with(|| base_rows[base_idx].clone())
            }
        }

        if truncated > 0 {
            let crossing = prev.edges_crossing(cutoff_coord);
            let mut sources_to_patch: BTreeSet<i64> = BTreeSet::new();
            let mut affected_segs: HashMap<usize, Option<i64>> = HashMap::new();

            for (source_coord, target_coord) in crossing {
                if source_coord < prev_base_coord || source_coord >= cutoff_coord {
                    continue;
                }
                sources_to_patch.insert(source_coord);
                let src_idx = (source_coord - prev_base_coord) as usize;
                let tgt_idx = (target_coord - prev_base_coord) as usize;
                let src_seg = prev
                    .lookup_loc(prev.row(src_idx).id.as_str())
                    .map(|l| l.segment);
                let tgt_seg = prev
                    .lookup_loc(prev.row(tgt_idx).id.as_str())
                    .map(|l| l.segment);

                if let Some(tseg) = tgt_seg {
                    let entry = affected_segs.entry(tseg).or_insert(None);
                    if src_seg == Some(tseg) {
                        *entry = Some(entry.map_or(source_coord, |s| s.max(source_coord)));
                    }
                }
                if let Some(sseg) = src_seg {
                    if Some(sseg) != tgt_seg {
                        let mut seg = state.segment(sseg);
                        if seg.close_target.is_some_and(|ct| ct >= cutoff_coord) {
                            seg.close_target = None;
                            seg.dangling_tail = true;
                            state.seg_overrides.insert(sseg, seg);
                        }
                    }
                }
            }

            for source_coord in sources_to_patch {
                let row = get_suffix_row_mut(
                    source_coord,
                    prev_base_coord,
                    origin_coord,
                    &mut surviving_prefix_rows,
                    &mut state.patched_base_rows,
                    &state.base_rows,
                );
                let lane = row.lane;
                let color = row.color_index;
                for conn in &mut row.connections {
                    if !conn.is_dangling
                        && (source_coord + conn.to_row_offset as i64) >= cutoff_coord
                    {
                        conn.to_lane = lane;
                        conn.to_row_offset = 1;
                        conn.color_index = color;
                        conn.is_dangling = true;
                    }
                }
            }

            for (tseg, max_surviving_source) in affected_segs {
                let mut seg = state.segment(tseg);
                if seg.visual_from < cutoff_coord && seg.last_row >= cutoff_coord {
                    let clear_from = if let Some(new_last) = max_surviving_source {
                        seg.last_row = new_last;
                        seg.dangling_tail = true;
                        seg.close_target = None;
                        state.seg_overrides.insert(tseg, seg);
                        new_last + 1
                    } else {
                        seg.visual_from.max(prev_base_coord)
                    };
                    for c in clear_from..cutoff_coord {
                        let row = get_suffix_row_mut(
                            c,
                            prev_base_coord,
                            origin_coord,
                            &mut surviving_prefix_rows,
                            &mut state.patched_base_rows,
                            &state.base_rows,
                        );
                        remove_active_lane(row, seg.column);
                    }
                }
            }
        }

        if k == 0 {
            state.prefix_rows = surviving_prefix_rows;
            return state;
        }

        // ---- 4. Prefix segment formation over `commits[0..k]`. -----------
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        enum SegRef {
            Existing(usize),
            New(usize),
        }

        #[derive(Debug, Clone)]
        struct NewSegDraft {
            alloc_from: i64,
            visual_from: i64,
            last_row: i64,
            close_target: Option<i64>,
            dangling_tail: bool,
            /// If this new prefix chain's first parent (or promoted parent)
            /// lands on a suffix commit, record `(suffix_seg_id, target_coord)`
            /// so we can extend that suffix segment in-place when free.
            suffix_target: Option<(usize, i64)>,
            /// Resolved final segment id (either absorbed into an existing
            /// segment or allocated as a brand-new segment).
            resolved_seg_id: usize,
            column: u32,
            color: u32,
            absorbed_into_suffix: bool,
        }

        impl NewSegDraft {
            fn new(alloc_from: i64, visual_from: i64, last_row: i64) -> Self {
                Self {
                    alloc_from,
                    visual_from,
                    last_row,
                    close_target: None,
                    dangling_tail: false,
                    suffix_target: None,
                    resolved_seg_id: 0,
                    column: 0,
                    color: 0,
                    absorbed_into_suffix: false,
                }
            }

            fn alloc_until(&self) -> i64 {
                let mut until = self.last_row;
                if let Some(target) = self.close_target {
                    until = until.max(target);
                }
                if self.dangling_tail {
                    until = until.max(self.last_row.saturating_add(1));
                }
                until
            }
        }

        enum PrefixConnSpec {
            Dangling,
            Edge { seg: SegRef, target_row: usize },
        }

        let mut new_segs: Vec<NewSegDraft> = Vec::new();
        let mut pending_prefix: HashMap<&str, SegRef> = HashMap::with_capacity(k);
        for &row in &prefix_mainline_rows {
            pending_prefix.insert(commits[row].id.as_str(), SegRef::Existing(MAINLINE_SEGMENT));
        }

        let mut prefix_seg_of_row: Vec<SegRef> = Vec::with_capacity(k);
        let mut prefix_conn_specs: Vec<Vec<PrefixConnSpec>> = Vec::with_capacity(k);
        // `(suffix_seg_id, merge_coord, target_coord)` for merge edges into suffix.
        let mut suffix_merge_peels: Vec<(usize, i64, i64)> = Vec::new();

        for (i, commit) in commits.iter().take(k).enumerate() {
            let coord_i = new_base_coord + i as i64;
            let seg_ref = match pending_prefix.remove(commit.id.as_str()) {
                Some(sr) => sr,
                None => {
                    new_segs.push(NewSegDraft::new(coord_i, coord_i, coord_i));
                    SegRef::New(new_segs.len() - 1)
                }
            };
            prefix_seg_of_row.push(seg_ref);
            if let SegRef::New(ns) = seg_ref {
                new_segs[ns].last_row = coord_i;
            }

            let mut continues_below = false;
            let mut specs = Vec::with_capacity(commit.parent_ids.len());

            for (p_idx, parent_id) in commit.parent_ids.iter().enumerate() {
                let target_row = row_for(parent_id).filter(|&r| r > i);
                let Some(parent_row) = target_row else {
                    specs.push(PrefixConnSpec::Dangling);
                    continue;
                };
                let target_coord = new_base_coord + parent_row as i64;

                if parent_row < k {
                    // Parent is in the prefix.
                    if p_idx == 0 {
                        match pending_prefix.get(parent_id.as_str()).copied() {
                            Some(owner) if owner != seg_ref => {
                                specs.push(PrefixConnSpec::Edge {
                                    seg: owner,
                                    target_row: parent_row,
                                });
                                if let SegRef::New(ns) = seg_ref {
                                    let d = &mut new_segs[ns];
                                    d.close_target = Some(
                                        d.close_target
                                            .map_or(target_coord, |e| e.max(target_coord)),
                                    );
                                }
                            }
                            Some(_) => {
                                specs.push(PrefixConnSpec::Edge {
                                    seg: seg_ref,
                                    target_row: parent_row,
                                });
                            }
                            None => {
                                pending_prefix.insert(parent_id.as_str(), seg_ref);
                                specs.push(PrefixConnSpec::Edge {
                                    seg: seg_ref,
                                    target_row: parent_row,
                                });
                            }
                        }
                        continues_below = true;
                    } else if let Some(&owner) = pending_prefix.get(parent_id.as_str()) {
                        specs.push(PrefixConnSpec::Edge {
                            seg: owner,
                            target_row: parent_row,
                        });
                    } else if !continues_below && seg_ref != SegRef::Existing(MAINLINE_SEGMENT) {
                        pending_prefix.insert(parent_id.as_str(), seg_ref);
                        specs.push(PrefixConnSpec::Edge {
                            seg: seg_ref,
                            target_row: parent_row,
                        });
                        continues_below = true;
                    } else {
                        new_segs.push(NewSegDraft::new(coord_i, coord_i + 1, target_coord));
                        let spawned = SegRef::New(new_segs.len() - 1);
                        pending_prefix.insert(parent_id.as_str(), spawned);
                        specs.push(PrefixConnSpec::Edge {
                            seg: spawned,
                            target_row: parent_row,
                        });
                    }
                } else {
                    // Parent is in the surviving suffix.
                    let suffix_seg = prev
                        .lookup_loc(parent_id.as_str())
                        .expect("surviving suffix parent must be indexed")
                        .segment;

                    if p_idx == 0 {
                        specs.push(PrefixConnSpec::Edge {
                            seg: SegRef::Existing(suffix_seg),
                            target_row: parent_row,
                        });
                        if let SegRef::New(ns) = seg_ref {
                            let d = &mut new_segs[ns];
                            d.suffix_target = Some((suffix_seg, target_coord));
                            d.close_target =
                                Some(d.close_target.map_or(target_coord, |e| e.max(target_coord)));
                        }
                        continues_below = true;
                    } else {
                        specs.push(PrefixConnSpec::Edge {
                            seg: SegRef::Existing(suffix_seg),
                            target_row: parent_row,
                        });
                        if !continues_below && seg_ref != SegRef::Existing(MAINLINE_SEGMENT) {
                            if let SegRef::New(ns) = seg_ref {
                                let d = &mut new_segs[ns];
                                d.suffix_target = Some((suffix_seg, target_coord));
                                d.close_target = Some(
                                    d.close_target.map_or(target_coord, |e| e.max(target_coord)),
                                );
                            }
                            continues_below = true;
                        } else {
                            suffix_merge_peels.push((suffix_seg, coord_i, target_coord));
                        }
                    }
                }
            }
            prefix_conn_specs.push(specs);
        }

        // Stub padding for new prefix segments ending in a dangling edge.
        for (i, specs) in prefix_conn_specs.iter().enumerate() {
            if specs.iter().any(|s| matches!(s, PrefixConnSpec::Dangling)) {
                if let SegRef::New(ns) = prefix_seg_of_row[i] {
                    let coord_i = new_base_coord + i as i64;
                    if new_segs[ns].last_row == coord_i && new_segs[ns].suffix_target.is_none() {
                        new_segs[ns].dangling_tail = true;
                    }
                }
            }
        }

        // ---- 5. Allocate columns & colors for new/extended segments. -----
        let mut extended_suffix_segs: HashMap<usize, i64> = HashMap::new();
        // Suffix rows needing `(column, color)` added to `active_lanes`.
        let mut suffix_lane_patches: Vec<(u32, u32, i64, i64)> = Vec::new();
        // Extra active lanes on prefix rows `(column, color, start_coord, end_coord_excl)`.
        let mut prefix_peel_spans: Vec<(u32, u32, i64, i64)> = Vec::new();

        // Reserve free intervals above suffix segments targeted by prefix merges
        // so fresh prefix segments do not land on top of a descending merge peel.
        for &(sseg, merge_coord, _target_coord) in &suffix_merge_peels {
            let seg = state.segment(sseg);
            if merge_coord < seg.alloc_from
                && state.is_col_free(seg.column, merge_coord, seg.alloc_from - 1)
            {
                state
                    .extra_col_occupancy
                    .entry(seg.column)
                    .or_default()
                    .push((merge_coord, seg.alloc_from - 1));
            }
            if merge_coord + 1 < seg.visual_from {
                prefix_peel_spans.push((
                    seg.column,
                    seg.color,
                    merge_coord + 1,
                    seg.visual_from.min(prev_base_coord),
                ));
                if seg.visual_from > prev_base_coord {
                    suffix_lane_patches.push((
                        seg.column,
                        seg.color,
                        prev_base_coord,
                        seg.visual_from,
                    ));
                }
            }
        }

        // Collect colors already live at the top boundary of the suffix so new
        // prefix segments avoid colliding with live neighbour colors.
        let palette = self.palette_size as usize;
        let mainline_color = (MAINLINE_COLOR % self.palette_size) as usize;
        let boundary_colors: Vec<u32> = prev.row(0).active_lane_colors.clone();
        let mut newly_allocated_intervals: Vec<(i64, i64, u32, u32)> = Vec::new();

        for ns_idx in 0..new_segs.len() {
            let alloc_from = new_segs[ns_idx].alloc_from;
            let visual_from = new_segs[ns_idx].visual_from;
            let alloc_until = new_segs[ns_idx].alloc_until().min(window_end_coord);

            // Try extending the target suffix tip in-place if its column is free.
            let mut absorbed = false;
            if let Some((sseg, target_coord)) = new_segs[ns_idx].suffix_target {
                if sseg != MAINLINE_SEGMENT && !extended_suffix_segs.contains_key(&sseg) {
                    let mut seg = state.segment(sseg);
                    if seg.alloc_from == target_coord
                        && seg.visual_from == target_coord
                        && state.is_col_free(seg.column, alloc_from, target_coord - 1)
                    {
                        let old_visual_from = seg.visual_from;
                        seg.alloc_from = alloc_from;
                        seg.visual_from = visual_from;
                        state.seg_overrides.insert(sseg, seg);
                        state
                            .extra_col_occupancy
                            .entry(seg.column)
                            .or_default()
                            .push((alloc_from, target_coord - 1));
                        extended_suffix_segs.insert(sseg, old_visual_from);
                        if old_visual_from > prev_base_coord {
                            suffix_lane_patches.push((
                                seg.column,
                                seg.color,
                                prev_base_coord,
                                old_visual_from,
                            ));
                        }
                        let draft = &mut new_segs[ns_idx];
                        draft.resolved_seg_id = sseg;
                        draft.column = seg.column;
                        draft.color = seg.color;
                        draft.absorbed_into_suffix = true;
                        newly_allocated_intervals.push((
                            alloc_from,
                            target_coord - 1,
                            seg.column,
                            seg.color,
                        ));
                        absorbed = true;
                    }
                }
            }
            if absorbed {
                continue;
            }

            // Allocate lowest free non-mainline column (>= 1).
            let mut col = 1u32;
            while !state.is_col_free(col, alloc_from, alloc_until) {
                col += 1;
            }
            state
                .extra_col_occupancy
                .entry(col)
                .or_default()
                .push((alloc_from, alloc_until));

            // Pick a deterministic color avoiding mainline color, overlapping
            // live colors, and adjacent same-column reuse.
            let mut in_use = vec![false; palette];
            in_use[mainline_color] = true;
            if alloc_until >= prev_base_coord {
                for &c in &boundary_colors {
                    if (c as usize) < palette {
                        in_use[c as usize] = true;
                    }
                }
            }
            let mut avoid: Option<u32> = None;
            for &(s, e, other_col, other_color) in &newly_allocated_intervals {
                if s <= alloc_until && alloc_from <= e {
                    if (other_color as usize) < palette {
                        in_use[other_color as usize] = true;
                    }
                } else if other_col == col
                    && (alloc_from <= e.saturating_add(ADJACENT_REUSE_ROWS as i64)
                        && s <= alloc_until.saturating_add(ADJACENT_REUSE_ROWS as i64))
                {
                    avoid = Some(other_color);
                }
            }

            let cursor = state.color_cursor % palette;
            let mut chosen = cursor as u32;
            let mut found = false;
            for step in 0..palette {
                let candidate = (cursor + step) % palette;
                if !in_use[candidate] && avoid != Some(candidate as u32) {
                    chosen = candidate as u32;
                    found = true;
                    break;
                }
            }
            if !found {
                for step in 0..palette {
                    let candidate = (cursor + step) % palette;
                    if !in_use[candidate] {
                        chosen = candidate as u32;
                        found = true;
                        break;
                    }
                }
            }
            if !found && palette > 1 && chosen as usize == mainline_color {
                chosen = ((mainline_color + 1) % palette) as u32;
            }
            state.color_cursor = (chosen as usize + 1) % palette;
            if state.color_cursor == mainline_color && palette > 1 {
                state.color_cursor = (state.color_cursor + 1) % palette;
            }

            let final_seg_id = state.base_segments.len() + state.extra_segments.len();
            let solved = SolvedSegment {
                alloc_from,
                visual_from,
                last_row: new_segs[ns_idx].last_row,
                close_target: new_segs[ns_idx].close_target,
                dangling_tail: new_segs[ns_idx].dangling_tail,
                pinned: false,
                column: col,
                color: chosen,
            };
            state.extra_segments.push(solved);

            let draft = &mut new_segs[ns_idx];
            draft.resolved_seg_id = final_seg_id;
            draft.column = col;
            draft.color = chosen;
            newly_allocated_intervals.push((alloc_from, alloc_until, col, chosen));
        }

        // Update mainline segment if extended into the prefix.
        if let Some(&first_ml_row) = prefix_mainline_rows.first() {
            let new_ml_tip_coord = new_base_coord + first_ml_row as i64;
            let mut ml_seg = state.segment(MAINLINE_SEGMENT);
            ml_seg.alloc_from = new_base_coord;
            ml_seg.visual_from = new_ml_tip_coord;
            state.seg_overrides.insert(MAINLINE_SEGMENT, ml_seg);
            state.mainline_tip_coord = Some(new_ml_tip_coord);
            if prev_ml_tip_coord > prev_base_coord {
                suffix_lane_patches.push((
                    MAINLINE_COLUMN,
                    MAINLINE_COLOR % self.palette_size,
                    prev_base_coord,
                    prev_ml_tip_coord,
                ));
            }
        }

        // ---- 6. Emit `k` new prefix rows. --------------------------------
        let mut starts_at: Vec<Vec<(u32, u32)>> = vec![Vec::new(); k + 1];
        let mut ends_before: Vec<Vec<u32>> = vec![Vec::new(); k + 1];

        let mut add_prefix_span = |col: u32, color: u32, start_c: i64, end_excl_c: i64| {
            let s = (start_c - new_base_coord).clamp(0, k as i64) as usize;
            let e = (end_excl_c - new_base_coord).clamp(0, k as i64) as usize;
            if s < e {
                starts_at[s].push((col, color));
                ends_before[e].push(col);
            }
        };

        if let Some(&first_ml_row) = prefix_mainline_rows.first() {
            add_prefix_span(
                MAINLINE_COLUMN,
                MAINLINE_COLOR % self.palette_size,
                new_base_coord + first_ml_row as i64,
                prev_base_coord,
            );
        }
        for draft in &new_segs {
            let end_excl = if draft.absorbed_into_suffix {
                prev_base_coord
            } else {
                (draft.last_row + 1).min(prev_base_coord)
            };
            add_prefix_span(draft.column, draft.color, draft.visual_from, end_excl);
        }
        for &(col, color, s_c, e_c) in &prefix_peel_spans {
            add_prefix_span(col, color, s_c, e_c);
        }

        let mut active: BTreeMap<u32, (u32, u32)> = BTreeMap::new(); // col -> (color, refcount)
        let mut new_prefix_rows = Vec::with_capacity(k + surviving_prefix_rows.len());

        let resolve_seg_info =
            |sr: SegRef, state: &SolvedGraphState, drafts: &[NewSegDraft]| -> (usize, u32, u32) {
                match sr {
                    SegRef::Existing(id) => {
                        let s = state.segment(id);
                        (id, s.column, s.color)
                    }
                    SegRef::New(idx) => {
                        let d = &drafts[idx];
                        (d.resolved_seg_id, d.column, d.color)
                    }
                }
            };

        for (i, commit) in commits.iter().take(k).enumerate() {
            for &col in &ends_before[i] {
                if let Some(entry) = active.get_mut(&col) {
                    if entry.1 <= 1 {
                        active.remove(&col);
                    } else {
                        entry.1 -= 1;
                    }
                }
            }
            for &(col, color) in &starts_at[i] {
                active
                    .entry(col)
                    .and_modify(|e| e.1 += 1)
                    .or_insert((color, 1));
            }

            let coord_i = new_base_coord + i as i64;
            let (seg_id, lane, color) = resolve_seg_info(prefix_seg_of_row[i], &state, &new_segs);

            state.extra_commit_index.insert(
                commit.id.clone(),
                CommitLoc {
                    coord: coord_i,
                    segment: seg_id,
                },
            );

            let mut active_lanes = Vec::with_capacity(active.len());
            let mut active_lane_colors = Vec::with_capacity(active.len());
            for (&col, &(lane_color, _)) in &active {
                active_lanes.push(col);
                active_lane_colors.push(lane_color);
            }

            let connections = prefix_conn_specs[i]
                .iter()
                .enumerate()
                .map(|(p_idx, spec)| match spec {
                    PrefixConnSpec::Dangling => LaneConnection {
                        from_lane: lane,
                        to_lane: lane,
                        to_row_offset: 1,
                        is_merge: p_idx > 0,
                        color_index: color,
                        is_dangling: true,
                    },
                    PrefixConnSpec::Edge { seg, target_row } => {
                        let (_, tgt_col, tgt_color) = resolve_seg_info(*seg, &state, &new_segs);
                        let target_coord = new_base_coord + *target_row as i64;
                        state.extra_edges.push((target_coord, coord_i));
                        LaneConnection {
                            from_lane: lane,
                            to_lane: tgt_col,
                            to_row_offset: (*target_row - i) as u32,
                            is_merge: p_idx > 0,
                            color_index: if p_idx == 0 { color } else { tgt_color },
                            is_dangling: false,
                        }
                    }
                })
                .collect();

            new_prefix_rows.push(VisualCommitRow {
                id: commit.id.clone(),
                parent_ids: commit.parent_ids.clone(),
                summary: commit.summary.clone(),
                author_name: commit.author_name.clone(),
                author_email: commit.author_email.clone(),
                timestamp: commit.timestamp,
                lane,
                color_index: color,
                active_lanes,
                active_lane_colors,
                connections,
                is_merge: commit.parent_ids.len() > 1,
                is_root: commit.parent_ids.is_empty(),
                is_mainline: seg_id == MAINLINE_SEGMENT,
            });
        }

        // ---- 7. Patch ONLY touched suffix rows. --------------------------
        for (col, color, start_c, end_excl_c) in suffix_lane_patches {
            let s = start_c.max(prev_base_coord);
            let e = end_excl_c.min(cutoff_coord);
            for c in s..e {
                let row = get_suffix_row_mut(
                    c,
                    prev_base_coord,
                    origin_coord,
                    &mut surviving_prefix_rows,
                    &mut state.patched_base_rows,
                    &state.base_rows,
                );
                insert_active_lane(row, col, color);
            }
        }

        new_prefix_rows.extend(surviving_prefix_rows);
        state.prefix_rows = new_prefix_rows;

        if state.prefix_rows.len() >= OVERLAY_COMPACT_THRESHOLD {
            state.compact();
        }
        state
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn make_commit(id: &str, parents: Vec<&str>) -> RawCommitNode {
        RawCommitNode {
            id: id.to_string(),
            parent_ids: parents.into_iter().map(String::from).collect(),
            timestamp: 1000,
            author_name: "Developer".to_string(),
            author_email: "dev@example.com".to_string(),
            summary: format!("Commit {}", id),
        }
    }

    #[test]
    fn test_linear_history() {
        let mut solver = LaneSolver::new(12);
        let commits = vec![
            make_commit("c3", vec!["c2"]),
            make_commit("c2", vec!["c1"]),
            make_commit("c1", vec![]),
        ];

        let result = solver.solve(&commits);
        assert_eq!(result.len(), 3);
        for row in &result {
            assert_eq!(row.lane, 0);
            assert!(!row.summary.is_empty());
        }
    }

    #[test]
    fn test_diamond_merge() {
        let mut solver = LaneSolver::new(12);
        let commits = vec![
            make_commit("m", vec!["b1", "b2"]),
            make_commit("b1", vec!["root"]),
            make_commit("b2", vec!["root"]),
            make_commit("root", vec![]),
        ];

        let result = solver.solve(&commits);
        assert_eq!(result.len(), 4);
        assert_eq!(result[0].lane, 0);
        assert_eq!(result[1].lane, 0);
        assert_eq!(result[2].lane, 1);
        assert_eq!(result[3].lane, 0);
    }

    #[test]
    fn test_concurrent_lanes_do_not_share_a_colour() {
        // Six branches live at once against a four-colour palette: the first
        // four must all differ, and none may collide with a live neighbour
        // while a free colour remains.
        let mut solver = LaneSolver::new(4);
        let commits = vec![
            make_commit("m", vec!["b1", "b2", "b3", "b4"]),
            make_commit("b1", vec!["root"]),
            make_commit("b2", vec!["root"]),
            make_commit("b3", vec!["root"]),
            make_commit("b4", vec!["root"]),
            make_commit("root", vec![]),
        ];
        let rows = solver.solve(&commits);
        let branch_colors: HashSet<u32> = rows[1..=4].iter().map(|r| r.color_index).collect();
        assert_eq!(
            branch_colors.len(),
            4,
            "four branches on screen together were given {} colours",
            branch_colors.len()
        );
    }

    /// The mainline's colour stays live while the merge chain descends. A
    /// branch peeling off the merge must not take the same colour while the
    /// palette still has a free slot.
    #[test]
    fn test_second_parent_colour_does_not_reuse_the_first_parent_edge_colour() {
        let mut solver = LaneSolver::new(4);
        let commits = vec![
            make_commit("keep", vec!["k"]),
            make_commit("park", vec!["m"]),
            make_commit("fill", vec!["f"]),
            make_commit("f", vec![]),
            make_commit("m", vec!["k", "s1", "s2", "s3"]),
            make_commit("k", vec![]),
            make_commit("s1", vec![]),
            make_commit("s2", vec![]),
            make_commit("s3", vec![]),
        ];
        let rows = solver.solve(&commits);
        let merge = rows.iter().find(|r| r.id == "m").expect("merge");
        let first = merge
            .connections
            .iter()
            .find(|c| !c.is_merge)
            .expect("first-parent edge");
        let merge_colors: HashSet<u32> = merge
            .connections
            .iter()
            .filter(|c| c.is_merge)
            .map(|c| c.color_index)
            .collect();
        assert!(
            !merge_colors.contains(&first.color_index),
            "a merged-in parent reused the still-visible first-parent colour {}",
            first.color_index
        );
    }

    #[test]
    fn test_parent_outside_the_window_is_marked_dangling() {
        // `tip` has a parent the window never loaded. The edge must not be
        // drawn into the unrelated commit that happens to be on the next row.
        let mut solver = LaneSolver::new(12);
        let commits = vec![
            make_commit("tip", vec!["cut-off"]),
            make_commit("other", vec![]),
        ];
        let rows = solver.solve(&commits);
        assert_eq!(rows[0].connections.len(), 1);
        assert!(rows[0].connections[0].is_dangling);
        assert!(!rows[1].connections.iter().any(|c| c.is_dangling));
    }

    #[test]
    fn test_in_window_parents_are_not_dangling() {
        let mut solver = LaneSolver::new(12);
        let commits = vec![make_commit("c2", vec!["c1"]), make_commit("c1", vec![])];
        let rows = solver.solve(&commits);
        assert_eq!(rows[0].connections[0].to_row_offset, 1);
        assert!(!rows[0].connections[0].is_dangling);
    }

    #[test]
    fn test_diamond_second_parent_gets_a_distinct_column() {
        let mut solver = LaneSolver::new(12);
        let commits = vec![
            make_commit("m", vec!["b1", "b2"]),
            make_commit("b1", vec!["root"]),
            make_commit("b2", vec!["root"]),
            make_commit("root", vec![]),
        ];
        let rows = solver.solve(&commits);
        let merge_edge = rows[0]
            .connections
            .iter()
            .find(|c| c.is_merge)
            .expect("merge commit has a second-parent edge");
        assert_ne!(
            merge_edge.to_lane, merge_edge.from_lane,
            "diamond second parent landed on the merge commit's own lane"
        );
    }

    #[test]
    fn test_octopus_merge_10_parents() {
        let mut solver = LaneSolver::new(12);
        let mut parents = Vec::new();
        let mut all_commits = Vec::new();

        for i in 1..=10 {
            let pid = format!("p{}", i);
            parents.push(pid.clone());
        }

        let parent_refs: Vec<&str> = parents.iter().map(|s| s.as_str()).collect();
        all_commits.push(make_commit("merge", parent_refs));

        for p in &parents {
            all_commits.push(make_commit(p, vec!["root"]));
        }
        all_commits.push(make_commit("root", vec![]));

        let result = solver.solve(&all_commits);
        assert_eq!(result.len(), 12);
        let mut lanes_used = HashSet::new();
        for row in &result[1..=10] {
            lanes_used.insert(row.lane);
        }
        assert_eq!(lanes_used.len(), 10);
    }

    #[test]
    fn test_octopus_merge_50_parents_stays_compact() {
        let mut solver = LaneSolver::new(12);
        let parents: Vec<String> = (1..=50).map(|i| format!("p{i}")).collect();
        let parent_refs: Vec<&str> = parents.iter().map(|s| s.as_str()).collect();
        let mut all_commits = vec![make_commit("merge", parent_refs)];
        for p in &parents {
            all_commits.push(make_commit(p, vec!["root"]));
        }
        all_commits.push(make_commit("root", vec![]));
        let rows = solver.solve(&all_commits);
        assert_eq!(rows.len(), 52);
        let mut lanes_used = HashSet::new();
        for row in &rows[1..=50] {
            lanes_used.insert(row.lane);
        }
        assert_eq!(lanes_used.len(), 50);
        assert_eq!(max_lane_used(&rows) + 1, 50);
    }

    #[test]
    fn test_parent_before_child_is_dangling_not_a_panic() {
        let mut solver = LaneSolver::new(12);
        let commits = vec![
            make_commit("parent", vec![]),
            make_commit("child", vec!["parent"]),
        ];
        let rows = solver.solve(&commits);
        assert_eq!(rows.len(), 2);
        assert!(rows[1].connections[0].is_dangling);
        assert_eq!(rows[1].connections[0].to_lane, rows[1].lane);
    }

    /// Shape: `e` reserves `m` on a high lane; `y` then frees a lower lane;
    /// `m`'s first parent `z` already lives on lane 0. The merged-in parent
    /// `t` must reuse the column `y` fully vacated instead of growing the
    /// graph — stable columns must not cost unbounded width.
    fn hole_then_merge_commits() -> Vec<RawCommitNode> {
        vec![
            make_commit("b1", vec!["z"]),     // b1 takes lane 0; z inherits lane 0
            make_commit("h", vec!["y"]),      // h takes lane 1; y inherits lane 1
            make_commit("e", vec!["m"]),      // e takes lane 2; m is pre-assigned lane 2
            make_commit("y", vec![]),         // y's own row ends lane 1's life
            make_commit("m", vec!["z", "t"]), // merge at lane 2; z already lives on lane 0
            make_commit("z", vec![]),
            make_commit("t", vec![]),
        ]
    }

    fn max_lane_used(rows: &[VisualCommitRow]) -> u32 {
        rows.iter()
            .flat_map(|r| {
                std::iter::once(r.lane)
                    .chain(r.active_lanes.iter().copied())
                    .chain(r.connections.iter().map(|c| c.to_lane))
            })
            .max()
            .unwrap_or(0)
    }

    #[test]
    fn test_second_parent_reuses_a_hole_instead_of_growing() {
        let mut solver = LaneSolver::new(12);
        let rows = solver.solve(&hole_then_merge_commits());
        let merge_row = rows.iter().find(|r| r.id == "m").expect("merge row");
        let merge_edge = merge_row
            .connections
            .iter()
            .find(|c| c.is_merge)
            .expect("merge commit has a second-parent edge");
        let t_row = rows.iter().find(|r| r.id == "t").expect("t");
        assert_eq!(
            t_row.lane, merge_edge.to_lane,
            "t must occupy the lane the merge edge was drawn to"
        );
        assert!(
            merge_edge.to_lane < 3,
            "t grew the graph to lane {} instead of reusing a hole at or below the merge",
            merge_edge.to_lane
        );
        assert_eq!(
            max_lane_used(&rows),
            2,
            "t grew the graph to lane {} instead of reusing the hole left by y",
            max_lane_used(&rows)
        );
    }

    /// Merge reserved on lane 0; lane 2's occupant has fully ended while
    /// lane 1 is still live. The merged-in parent must land on the fully
    /// vacated column — never on the merge commit's own lane, and never on
    /// a new column.
    #[test]
    fn test_second_parent_prefers_a_hole_over_the_merge_lane() {
        let mut solver = LaneSolver::new(12);
        let commits = vec![
            make_commit("a", vec!["m"]),       // lane 0; m reserved on 0
            make_commit("b", vec!["pb"]),      // lane 1; pb reserved on 1
            make_commit("c", vec!["pc"]),      // lane 2; pc reserved on 2
            make_commit("pc", vec![]),         // lane 2's life ends
            make_commit("m", vec!["pb", "t"]), // merge on 0; pb already on 1
            make_commit("pb", vec![]),
            make_commit("t", vec![]),
        ];
        let rows = solver.solve(&commits);
        let merge_row = rows.iter().find(|r| r.id == "m").expect("merge");
        let merge_edge = merge_row
            .connections
            .iter()
            .find(|c| c.is_merge)
            .expect("second-parent edge");
        assert_ne!(
            merge_edge.to_lane, merge_edge.from_lane,
            "feature parent reused the merge commit's own lane while a hole existed"
        );
        assert_eq!(
            max_lane_used(&rows),
            2,
            "preferring a non-merge hole must not grow the graph (got width {})",
            max_lane_used(&rows) + 1
        );
    }

    /// Repeated "park a merge on a high reserved lane after lower lanes
    /// free" must not ratchet width: interval allocation recycles columns
    /// whose occupants fully ended, so a handful of live branches can never
    /// paint dozens of empty columns.
    #[test]
    fn test_repeated_merges_do_not_ratchet_width() {
        let mut commits = Vec::new();
        // Newest first: 24 cycles of (dummy tip, merge reserved high).
        for i in (0..24).rev() {
            let dummy = format!("d{i}");
            let dummy_parent = format!("dp{i}");
            let merge = format!("m{i}");
            let feature = format!("f{i}");
            let mainline = if i == 0 {
                "root".to_string()
            } else {
                format!("m{}", i - 1)
            };
            commits.push(make_commit(&format!("t{i}"), vec![&dummy]));
            commits.push(make_commit(&format!("e{i}"), vec![&merge]));
            commits.push(make_commit(&dummy, vec![&dummy_parent]));
            commits.push(make_commit(&dummy_parent, vec![]));
            commits.push(make_commit(&merge, vec![&mainline, &feature]));
            commits.push(make_commit(&feature, vec![]));
        }
        commits.push(make_commit("root", vec![]));

        let mut solver = LaneSolver::new(12);
        let rows = solver.solve(&commits);
        let max_lane = max_lane_used(&rows);
        let max_live = rows
            .iter()
            .map(|r| r.active_lanes.len() as u32)
            .max()
            .unwrap_or(0);
        assert!(
            max_lane < max_live + 2,
            "width {} for max live {} — lanes drifted right of live occupancy",
            max_lane + 1,
            max_live
        );
    }

    /// An empty parent id is not a real commit. The corresponding
    /// connection is still emitted (index k still matches parent_ids[k])
    /// but as a dangling stub on the child's own lane, and an ordinary
    /// segment's column continues straight into the first live parent
    /// instead of widening the graph.
    #[test]
    fn test_empty_parent_id_does_not_allocate_a_column() {
        let mut solver = LaneSolver::new(12);
        let commits = vec![make_commit("m", vec!["p", ""]), make_commit("p", vec![])];
        let rows = solver.solve(&commits);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].connections.len(), 2);
        assert!(rows[0].connections[1].is_dangling);
        assert_eq!(rows[0].connections[1].to_lane, rows[0].lane);
        assert_eq!(max_lane_used(&rows), 0);

        // Empty FIRST parent on a feature segment must not steal the
        // first-parent column either: `m` sits under a mainline tip, so it
        // is an ordinary segment and inherits its live merged-in parent.
        let mut solver = LaneSolver::new(12);
        let commits = vec![
            make_commit("tip", vec!["r"]),
            make_commit("m", vec!["", "p"]),
            make_commit("p", vec![]),
            make_commit("r", vec![]),
        ];
        let rows = solver.solve(&commits);
        assert!(rows[1].connections[0].is_dangling);
        assert!(!rows[1].connections[1].is_dangling);
        assert_eq!(rows[1].connections[0].to_lane, rows[1].lane);
        assert_eq!(rows[2].lane, rows[1].lane, "p continues m's own column");
        assert_eq!(max_lane_used(&rows), 1);
    }

    /// The mainline follows first parents strictly. With an empty FIRST
    /// parent on the mainline tip, the rail ends in a stub and the live
    /// merged-in parent opens its own column: painting it in the mainline
    /// colour on column 0 would present a merged branch as main's history.
    #[test]
    fn test_mainline_does_not_inherit_a_merged_in_parent_past_an_empty_first_parent() {
        let mut solver = LaneSolver::new(12);
        let commits = vec![make_commit("m", vec!["", "p"]), make_commit("p", vec![])];
        let rows = solver.solve(&commits);
        assert!(rows[0].is_mainline);
        assert!(rows[0].connections[0].is_dangling);
        assert_eq!(rows[0].connections[0].to_lane, MAINLINE_COLUMN);
        assert!(!rows[0].connections[1].is_dangling);
        assert_eq!(rows[0].connections[1].to_lane, 1);
        assert_eq!(rows[1].lane, 1);
        assert!(!rows[1].is_mainline);
        assert_ne!(rows[1].color_index, MAINLINE_COLOR);
    }

    /// Duplicate ids are corrupt input. Endpoint lookup must pin the FIRST
    /// occurrence so a later twin cannot steal edges and paint a line into
    /// the wrong row.
    #[test]
    fn test_duplicate_commit_id_pins_the_first_occurrence() {
        let mut solver = LaneSolver::new(12);
        let commits = vec![
            make_commit("child", vec!["dup"]),
            make_commit("dup", vec!["p"]),
            make_commit("dup", vec!["p"]),
            make_commit("p", vec![]),
        ];
        let rows = solver.solve(&commits);
        assert_eq!(rows.len(), 4);
        let edge = &rows[0].connections[0];
        assert!(!edge.is_dangling);
        assert_eq!(edge.to_row_offset, 1);
        assert_eq!(rows[1].id, "dup");
    }

    /// A feature merge whose first parent left the window continues
    /// straight down into its first live merged-in parent instead of
    /// peeling that branch onto a fresh column beside a stub.
    #[test]
    fn test_window_cut_first_parent_promotes_the_next_live_parent() {
        let mut solver = LaneSolver::new(12);
        let commits = vec![
            make_commit("tip", vec!["r"]),
            make_commit("m", vec!["ghost", "p"]),
            make_commit("p", vec![]),
            make_commit("r", vec![]),
        ];
        let rows = solver.solve(&commits);
        assert!(!rows[1].is_mainline, "precondition: m is a feature segment");
        assert!(rows[1].connections[0].is_dangling);
        let live = &rows[1].connections[1];
        assert!(!live.is_dangling);
        assert_eq!(
            live.to_lane, rows[1].lane,
            "the surviving parent must continue the merge's own column"
        );
        assert_eq!(rows[2].lane, rows[1].lane);
        assert_eq!(max_lane_used(&rows), 1);
    }

    /// The mainline never inherits: when the window cuts main's first
    /// parent under a merge, the rail ends with a stub and the merged-in
    /// branch opens its own column. Continuing column 0 in main's colour
    /// through a merged branch would present that branch as main's own
    /// history, and the rows would jump columns on the next "load more".
    #[test]
    fn test_mainline_ends_with_a_stub_at_a_window_cut_instead_of_inheriting() {
        let mut solver = LaneSolver::new(12);
        let commits = vec![
            make_commit("m", vec!["ghost", "p"]),
            make_commit("p", vec![]),
        ];
        let rows = solver.solve(&commits);
        assert!(rows[0].is_mainline);
        assert!(rows[0].connections[0].is_dangling);
        let live = &rows[0].connections[1];
        assert!(!live.is_dangling);
        assert_eq!(live.to_lane, 1, "the merged-in branch opens its own column");
        assert_eq!(rows[1].lane, 1);
        assert!(!rows[1].is_mainline);
        assert_ne!(rows[1].color_index, MAINLINE_COLOR);
    }

    fn hint(branch_tips: &[&str], fallback: Option<&str>) -> MainlineHint {
        MainlineHint {
            branch_tips: branch_tips.iter().map(|s| s.to_string()).collect(),
            fallback_tip: fallback.map(String::from),
        }
    }

    fn lane_of(rows: &[VisualCommitRow], id: &str) -> u32 {
        rows.iter().find(|r| r.id == id).expect(id).lane
    }

    fn mainline_ids(rows: &[VisualCommitRow]) -> Vec<&str> {
        rows.iter()
            .filter(|r| r.is_mainline)
            .map(|r| r.id.as_str())
            .collect()
    }

    /// The defect the pinned mainline exists to fix: `--topo-order` lists
    /// the merged feature `f2, f1` above the main commits `m2, m1`, so `f1`
    /// reaches the shared ancestor `m0` first in row order. Without a
    /// reservation, `f1` owned `m0` and main's own chain closed into the
    /// feature's column — main jogged sideways at its own fork point.
    #[test]
    fn test_feature_reaching_a_main_ancestor_first_does_not_displace_main() {
        let commits = vec![
            make_commit("f2", vec!["f1"]),
            make_commit("m2", vec!["m1"]),
            make_commit("f1", vec!["m0"]),
            make_commit("m1", vec!["m0"]),
            make_commit("m0", vec![]),
        ];
        let rows = LaneSolver::new(12).solve_with_mainline(&commits, &hint(&["m2"], None));
        assert_eq!(mainline_ids(&rows), vec!["m2", "m1", "m0"]);
        for id in ["m2", "m1", "m0"] {
            assert_eq!(
                lane_of(&rows, id),
                MAINLINE_COLUMN,
                "{id} left the mainline column"
            );
        }
        assert_eq!(lane_of(&rows, "f2"), 1);
        assert_eq!(lane_of(&rows, "f1"), 1);
        let f1 = rows.iter().find(|r| r.id == "f1").unwrap();
        let close = &f1.connections[0];
        assert_eq!(
            close.to_lane, MAINLINE_COLUMN,
            "f1 must close INTO main, not own m0"
        );
        assert_eq!(close.to_row_offset, 2);
        // The main chain's own edges are straight verticals.
        for id in ["m2", "m1"] {
            let row = rows.iter().find(|r| r.id == id).unwrap();
            assert_eq!(row.connections[0].to_lane, MAINLINE_COLUMN);
        }
        assert_eq!(
            max_lane_used(&rows),
            1,
            "two concurrent branches, two columns"
        );
    }

    /// Unhinted, the newest commit's chain is the mainline — and it is
    /// pre-reserved just the same, so even that chain can no longer be
    /// displaced by a sibling that reaches its ancestor first.
    #[test]
    fn test_unhinted_solve_pins_the_newest_commits_chain() {
        let commits = vec![
            make_commit("a2", vec!["a1"]),
            make_commit("b2", vec!["b1"]),
            make_commit("b1", vec!["base"]),
            make_commit("a1", vec!["base"]),
            make_commit("base", vec![]),
        ];
        let rows = LaneSolver::new(12).solve(&commits);
        assert_eq!(mainline_ids(&rows), vec!["a2", "a1", "base"]);
        for id in ["a2", "a1", "base"] {
            assert_eq!(lane_of(&rows, id), MAINLINE_COLUMN);
        }
        assert_eq!(lane_of(&rows, "b2"), 1);
        assert_eq!(lane_of(&rows, "b1"), 1);
    }

    /// When feature tips are newer than main's tip, main still owns column
    /// 0: the rows above its tip simply leave that column empty rather than
    /// letting a feature borrow it and forcing main to start further right.
    #[test]
    fn test_mainline_below_newer_tips_keeps_column_zero_empty_above_it() {
        let commits = vec![
            make_commit("f2", vec!["f1"]),
            make_commit("f1", vec!["m2"]),
            make_commit("m2", vec!["m1"]),
            make_commit("m1", vec![]),
        ];
        let rows = LaneSolver::new(12).solve_with_mainline(&commits, &hint(&["m2"], None));
        assert_eq!(mainline_ids(&rows), vec!["m2", "m1"]);
        assert_eq!(lane_of(&rows, "m2"), 0);
        assert_eq!(lane_of(&rows, "f2"), 1);
        assert_eq!(lane_of(&rows, "f1"), 1);
        for row in &rows[..2] {
            assert!(
                !row.active_lanes.contains(&MAINLINE_COLUMN),
                "column 0 must stay empty above the mainline tip, row {} shows it",
                row.id
            );
        }
        assert!(rows[2].active_lanes.contains(&MAINLINE_COLUMN));
        assert_eq!(rows[1].connections[0].to_lane, MAINLINE_COLUMN);
        assert_eq!(rows[0].color_index, rows[1].color_index);
        assert_ne!(rows[0].color_index, MAINLINE_COLOR);
    }

    /// A remote-tracking branch that is ahead of the local one continues
    /// the same rail: local `main` anchors, and the chain extends upward
    /// through `origin/main` because its first-parent chain passes through
    /// the anchor.
    #[test]
    fn test_remote_tracking_tip_ahead_of_local_extends_the_mainline() {
        let commits = vec![
            make_commit("o2", vec!["o1"]),
            make_commit("o1", vec!["m2"]),
            make_commit("m2", vec!["m1"]),
            make_commit("m1", vec![]),
        ];
        let rows = LaneSolver::new(12).solve_with_mainline(&commits, &hint(&["m2", "o2"], None));
        assert_eq!(mainline_ids(&rows), vec!["o2", "o1", "m2", "m1"]);
        assert!(rows.iter().all(|r| r.lane == MAINLINE_COLUMN));
        assert_eq!(max_lane_used(&rows), 0);
    }

    /// A diverged remote does not extend the rail: its chain never reaches
    /// the local tip, so it is an ordinary branch closing into main.
    #[test]
    fn test_diverged_remote_does_not_extend_the_mainline() {
        let commits = vec![
            make_commit("o1", vec!["m1"]),
            make_commit("m2", vec!["m1"]),
            make_commit("m1", vec![]),
        ];
        let rows = LaneSolver::new(12).solve_with_mainline(&commits, &hint(&["m2", "o1"], None));
        assert_eq!(mainline_ids(&rows), vec!["m2", "m1"]);
        assert_eq!(lane_of(&rows, "o1"), 1);
        assert_eq!(rows[0].connections[0].to_lane, MAINLINE_COLUMN);
    }

    /// The fallback tip anchors only when no branch tip is loaded, and is
    /// never extended through: HEAD on a feature forked from main's tip
    /// must not paint the feature as main.
    #[test]
    fn test_fallback_tip_anchors_without_extension() {
        let commits = vec![
            make_commit("h2", vec!["h1"]),
            make_commit("h1", vec!["m2"]),
            make_commit("m2", vec!["m1"]),
            make_commit("m1", vec![]),
        ];
        // Branch tip loaded: HEAD's chain passes through it but must not
        // extend the rail.
        let rows = LaneSolver::new(12).solve_with_mainline(&commits, &hint(&["m2"], Some("h2")));
        assert_eq!(mainline_ids(&rows), vec!["m2", "m1"]);
        assert_eq!(lane_of(&rows, "h2"), 1);

        // Branch tip absent: HEAD anchors.
        let rows =
            LaneSolver::new(12).solve_with_mainline(&commits, &hint(&["absent"], Some("h2")));
        assert_eq!(mainline_ids(&rows), vec!["h2", "h1", "m2", "m1"]);
        assert_eq!(max_lane_used(&rows), 0);

        // Nothing resolves: the newest commit anchors.
        let rows = LaneSolver::new(12)
            .solve_with_mainline(&commits, &hint(&["absent", ""], Some("also-absent")));
        assert_eq!(mainline_ids(&rows), vec!["h2", "h1", "m2", "m1"]);
    }

    /// The mainline always paints in palette slot 0, and no concurrent
    /// branch takes that slot while another is free.
    #[test]
    fn test_mainline_paints_in_colour_zero_and_neighbours_avoid_it() {
        let commits = vec![
            make_commit("f", vec!["m1"]),
            make_commit("g", vec!["m1"]),
            make_commit("m2", vec!["m1"]),
            make_commit("m1", vec![]),
        ];
        let rows = LaneSolver::new(4).solve_with_mainline(&commits, &hint(&["m2"], None));
        for row in &rows {
            if row.is_mainline {
                assert_eq!(row.color_index, MAINLINE_COLOR, "{} is off-palette", row.id);
            } else {
                assert_ne!(
                    row.color_index, MAINLINE_COLOR,
                    "{} stole main's colour",
                    row.id
                );
            }
        }
    }

    /// Column 0 belongs to the mainline for the whole window: nothing is
    /// drawn there below main's root, however much room that leaves.
    #[test]
    fn test_mainline_column_is_never_recycled_below_its_root() {
        let commits = vec![
            make_commit("m2", vec!["m1"]),
            make_commit("m1", vec![]),
            make_commit("orphan", vec![]),
            make_commit("other", vec!["other-root"]),
            make_commit("other-root", vec![]),
        ];
        let rows = LaneSolver::new(12).solve(&commits);
        assert_eq!(mainline_ids(&rows), vec!["m2", "m1"]);
        for row in &rows[2..] {
            assert_ne!(
                row.lane, MAINLINE_COLUMN,
                "{} was drawn on main's column",
                row.id
            );
            assert!(!row.active_lanes.contains(&MAINLINE_COLUMN));
        }
    }

    /// The row flags and the pinned chain agree with an independent walk of
    /// first parents from the tip, for a merge-heavy shape.
    #[test]
    fn test_is_mainline_matches_the_first_parent_chain_from_the_tip() {
        let commits = vec![
            make_commit("m3", vec!["m2", "f2"]),
            make_commit("f2", vec!["f1"]),
            make_commit("m2", vec!["m1", "g1"]),
            make_commit("g1", vec!["m1"]),
            make_commit("f1", vec!["m1"]),
            make_commit("m1", vec!["m0"]),
            make_commit("m0", vec![]),
        ];
        let rows = LaneSolver::new(12).solve_with_mainline(&commits, &hint(&["m3"], None));
        assert_eq!(mainline_ids(&rows), vec!["m3", "m2", "m1", "m0"]);
        for row in &rows {
            assert_eq!(row.is_mainline, row.lane == MAINLINE_COLUMN, "{}", row.id);
            for conn in &row.connections {
                if conn.is_dangling {
                    continue;
                }
                let target = &rows[rows.iter().position(|r| r.id == row.id).unwrap()
                    + conn.to_row_offset as usize];
                assert_eq!(conn.to_lane, target.lane, "{} -> {}", row.id, target.id);
            }
        }
        // Both merged-in branches peel right and close back into column 0.
        assert_eq!(lane_of(&rows, "f2"), 1);
        assert_eq!(lane_of(&rows, "f1"), 1);
        assert_eq!(lane_of(&rows, "g1"), 2);
    }

    fn assert_incremental_invariants(
        commits: &[RawCommitNode],
        rows: &[VisualCommitRow],
        palette_size: u32,
    ) {
        assert_eq!(rows.len(), commits.len());
        let id_to_row: HashMap<&str, usize> = commits
            .iter()
            .enumerate()
            .filter(|(_, c)| !c.id.is_empty())
            .map(|(i, c)| (c.id.as_str(), i))
            .collect();

        for (i, row) in rows.iter().enumerate() {
            assert_eq!(row.id, commits[i].id);
            assert_eq!(row.parent_ids, commits[i].parent_ids);
            assert_eq!(row.connections.len(), commits[i].parent_ids.len());
            assert!(
                row.active_lanes.contains(&row.lane),
                "row {} lane {} missing from active_lanes {:?}",
                row.id,
                row.lane,
                row.active_lanes
            );
            assert!(
                row.active_lanes.windows(2).all(|w| w[0] < w[1]),
                "row {} active_lanes not strictly ascending: {:?}",
                row.id,
                row.active_lanes
            );
            assert_eq!(row.active_lanes.len(), row.active_lane_colors.len());
            assert!(row.color_index < palette_size);
            if row.is_mainline {
                assert_eq!(row.lane, MAINLINE_COLUMN);
                assert_eq!(row.color_index, MAINLINE_COLOR % palette_size);
            } else {
                assert_ne!(
                    row.lane, MAINLINE_COLUMN,
                    "non-mainline row {} placed on MAINLINE_COLUMN",
                    row.id
                );
            }
            for (k, conn) in row.connections.iter().enumerate() {
                assert_eq!(conn.from_lane, row.lane);
                assert_eq!(conn.is_merge, k > 0);
                assert!(conn.color_index < palette_size);
                let pid = &commits[i].parent_ids[k];
                if conn.is_dangling {
                    assert_eq!(conn.to_row_offset, 1);
                    assert_eq!(conn.to_lane, row.lane);
                    assert!(
                        pid.is_empty() || id_to_row.get(pid.as_str()).is_none_or(|&r| r <= i),
                        "dangling edge on {} points to in-window parent {}",
                        row.id,
                        pid
                    );
                } else {
                    let target_idx = i + conn.to_row_offset as usize;
                    assert!(
                        target_idx < rows.len(),
                        "edge on {} points past window_end ({} >= {})",
                        row.id,
                        target_idx,
                        rows.len()
                    );
                    assert_eq!(rows[target_idx].id, *pid);
                    assert_eq!(conn.to_lane, rows[target_idx].lane);
                }
            }
        }
    }

    #[test]
    fn test_incremental_prefix_prepend_has_zero_suffix_churn() {
        let mut solver = LaneSolver::new(12);
        let initial = vec![
            make_commit("f2", vec!["f1"]),
            make_commit("m2", vec!["m1", "g1"]),
            make_commit("g1", vec!["m1"]),
            make_commit("f1", vec!["m1"]),
            make_commit("m1", vec!["m0"]),
            make_commit("m0", vec![]),
        ];
        let h = hint(&["m2"], None);
        let prev = solver.solve_with_state(&initial, &h);
        assert!(!prev.was_incremental());
        let prev_rows = prev.to_visual_rows();

        // Prepend a new feature commit on top of f2 and a brand-new branch tip.
        let mut next_commits = vec![
            make_commit("new_branch", vec!["m2"]),
            make_commit("f3", vec!["f2"]),
        ];
        next_commits.extend(initial.clone());

        let next_state = solver.solve_incremental(&prev, &next_commits, &h);
        assert!(next_state.was_incremental());
        let next_rows = next_state.to_visual_rows();
        assert_incremental_invariants(&next_commits, &next_rows, 12);

        // Every surviving suffix commit keeps its exact column and color.
        for (j, old_row) in prev_rows.iter().enumerate() {
            let new_row = &next_rows[j + 2];
            assert_eq!(new_row.id, old_row.id);
            assert_eq!(
                new_row.lane, old_row.lane,
                "suffix commit {} shifted lane {} -> {}",
                old_row.id, old_row.lane, new_row.lane
            );
            assert_eq!(new_row.color_index, old_row.color_index);
        }
        // f3 extended f2's branch in place on the same column and color.
        assert_eq!(lane_of(&next_rows, "f3"), lane_of(&prev_rows, "f2"));
    }

    #[test]
    fn test_incremental_mainline_extension_keeps_trunk_on_column_zero() {
        let mut solver = LaneSolver::new(12);
        let initial = vec![
            make_commit("f1", vec!["m1"]),
            make_commit("m2", vec!["m1"]),
            make_commit("m1", vec!["m0"]),
            make_commit("m0", vec![]),
        ];
        let prev = solver.solve_with_state(&initial, &hint(&["m2"], None));
        let prev_rows = prev.to_visual_rows();
        assert!(!prev_rows[0].active_lanes.contains(&MAINLINE_COLUMN));

        // Advance main to m3 -> m2 (merging f1).
        let mut next_commits = vec![make_commit("m3", vec!["m2", "f1"])];
        next_commits.extend(initial.clone());

        let next = solver.solve_incremental(&prev, &next_commits, &hint(&["m3"], None));
        assert!(next.was_incremental());
        let rows = next.to_visual_rows();
        assert_incremental_invariants(&next_commits, &rows, 12);
        assert_eq!(mainline_ids(&rows), vec!["m3", "m2", "m1", "m0"]);
        assert_eq!(lane_of(&rows, "m3"), MAINLINE_COLUMN);
        assert_eq!(rows[0].color_index, MAINLINE_COLOR);
        // f1 sits between m3 and m2, so column 0 now passes through f1's row.
        assert!(rows[1].active_lanes.contains(&MAINLINE_COLUMN));
        // Suffix columns did not move.
        for (j, old_row) in prev_rows.iter().enumerate() {
            assert_eq!(rows[j + 1].lane, old_row.lane);
        }
    }

    #[test]
    fn test_incremental_window_truncation_converts_cutoff_edges_to_dangling_stubs() {
        let mut solver = LaneSolver::new(12);
        // Window of size 5.
        let initial = vec![
            make_commit("m4", vec!["m3", "f2"]),
            make_commit("f2", vec!["f1"]),
            make_commit("m3", vec!["m2"]),
            make_commit("f1", vec!["m2"]),
            make_commit("m2", vec![]),
        ];
        let prev = solver.solve_with_state(&initial, &hint(&["m4"], None));

        // Prepend 2 new commits and truncate to window size 5 (drops f1 and m2).
        let next_commits = vec![
            make_commit("m5", vec!["m4"]),
            make_commit("b1", vec!["m4"]),
            initial[0].clone(), // m4 (live: m3, f2)
            initial[1].clone(), // f2 (parent f1 was truncated -> must dangle!)
            initial[2].clone(), // m3 (parent m2 was truncated -> must dangle!)
        ];
        let next = solver.solve_incremental(&prev, &next_commits, &hint(&["m5"], None));
        assert!(next.was_incremental());
        let rows = next.to_visual_rows();
        assert_incremental_invariants(&next_commits, &rows, 12);

        let f2_row = rows.iter().find(|r| r.id == "f2").unwrap();
        assert_eq!(f2_row.connections.len(), 1);
        assert!(f2_row.connections[0].is_dangling);
        assert_eq!(f2_row.connections[0].to_row_offset, 1);
        assert_eq!(f2_row.connections[0].to_lane, f2_row.lane);

        let m3_row = rows.iter().find(|r| r.id == "m3").unwrap();
        assert_eq!(m3_row.connections.len(), 1);
        assert!(m3_row.connections[0].is_dangling);
        assert_eq!(m3_row.connections[0].to_row_offset, 1);
        assert_eq!(m3_row.connections[0].to_lane, MAINLINE_COLUMN);

        // f2's column must no longer appear as active on row m3 below its dangling stub.
        assert!(!m3_row.active_lanes.contains(&f2_row.lane));
    }

    #[test]
    fn test_incremental_falls_back_on_rebase_amend_replace_and_mainline_change() {
        let mut solver = LaneSolver::new(12);
        let initial = vec![
            make_commit("f1", vec!["m1"]),
            make_commit("m2", vec!["m1"]),
            make_commit("m1", vec!["m0"]),
            make_commit("m0", vec![]),
        ];
        let h = hint(&["m2"], None);
        let prev = solver.solve_with_state(&initial, &h);

        // 1. Amend: summary changed on m2.
        let mut amended = initial.clone();
        amended[1].summary = "Amended commit message".to_string();
        let state = solver.solve_incremental(&prev, &amended, &h);
        assert!(!state.was_incremental(), "amend must trigger full fallback");
        assert_incremental_invariants(&amended, &state.to_visual_rows(), 12);

        // 2. Replace ref: parent_ids mutated under the same id.
        let mut replaced = initial.clone();
        replaced[0].parent_ids = vec!["m0".to_string()];
        let state = solver.solve_incremental(&prev, &replaced, &h);
        assert!(
            !state.was_incremental(),
            "replace ref parent change must trigger full fallback"
        );
        assert_incremental_invariants(&replaced, &state.to_visual_rows(), 12);

        // 3. Rebase: f1 replaced by f1_rebased.
        let rebased = vec![
            make_commit("f1_rebased", vec!["m2"]),
            make_commit("m2", vec!["m1"]),
            make_commit("m1", vec!["m0"]),
            make_commit("m0", vec![]),
        ];
        let state = solver.solve_incremental(&prev, &rebased, &h);
        assert!(
            !state.was_incremental(),
            "rebase must trigger full fallback"
        );
        assert_incremental_invariants(&rebased, &state.to_visual_rows(), 12);

        // 4. Mainline switch: hint switches from m2 to f1.
        let state = solver.solve_incremental(&prev, &initial, &hint(&["f1"], None));
        assert!(
            !state.was_incremental(),
            "mainline anchor switch must trigger full fallback"
        );
        let rows = state.to_visual_rows();
        assert_incremental_invariants(&initial, &rows, 12);
        assert_eq!(mainline_ids(&rows), vec!["f1", "m1", "m0"]);
    }

    #[test]
    fn test_incremental_edge_cases_octopus_crisscross_orphan_shallow_detached() {
        let mut solver = LaneSolver::new(12);
        let initial = vec![
            make_commit("c2", vec!["c1", "b1"]),
            make_commit("b2", vec!["b1", "c1"]), // criss-cross
            make_commit("c1", vec!["shallow_parent"]),
            make_commit("b1", vec![UNKNOWN_PARENT]), // shallow boundary
            make_commit("orphan_root", vec![]),
            make_commit("shallow_parent", vec![UNKNOWN_PARENT]),
        ];
        let h = hint(&[], Some("c2")); // detached HEAD fallback
        let prev = solver.solve_with_state(&initial, &h);
        let prev_rows = prev.to_visual_rows();

        // Prepend an octopus merge + an orphan commit + a graft-like root.
        let mut next_commits = vec![
            make_commit("octo", vec!["c2", "b2", "orphan_root", UNKNOWN_PARENT]),
            make_commit("graft_root", vec![]),
        ];
        next_commits.extend(initial.clone());

        let next = solver.solve_incremental(&prev, &next_commits, &hint(&[], Some("octo")));
        assert!(next.was_incremental());
        let rows = next.to_visual_rows();
        assert_incremental_invariants(&next_commits, &rows, 12);

        // Zero suffix churn across all surviving commits.
        for (j, old_row) in prev_rows.iter().enumerate() {
            assert_eq!(rows[j + 2].lane, old_row.lane);
        }
        // Determinism: running again on identical (prev, commits, hint) yields exact same rows.
        let again = solver.solve_incremental(&prev, &next_commits, &hint(&[], Some("octo")));
        assert_eq!(again.to_visual_rows(), rows);
    }
}
