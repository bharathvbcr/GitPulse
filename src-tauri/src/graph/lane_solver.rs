// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::binary::LaneSegment;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap};

/// Conversion trait allowing [`LaneSolver::solve`],
/// [`LaneSolver::solve_with_mainline`], and [`LaneSolver::solve_with_hints`]
/// to take owned `Vec<RawCommitNode>` without cloning commit strings while
/// keeping borrowed slice callers working.
pub trait IntoCommitVec {
    fn into_commit_vec(self) -> Vec<RawCommitNode>;
}

impl IntoCommitVec for Vec<RawCommitNode> {
    #[inline]
    fn into_commit_vec(self) -> Vec<RawCommitNode> {
        self
    }
}

impl IntoCommitVec for &[RawCommitNode] {
    #[inline]
    fn into_commit_vec(self) -> Vec<RawCommitNode> {
        self.to_vec()
    }
}

impl IntoCommitVec for &Vec<RawCommitNode> {
    #[inline]
    fn into_commit_vec(self) -> Vec<RawCommitNode> {
        self.clone()
    }
}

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
    /// Present only on virtualized summary rows representing a collapsed
    /// linear chain of unlabelled commits. Omitted on normal commit rows so
    /// standard rows carry zero extra serialized bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collapsed_run: Option<crate::graph::collapse::CollapsedLinearRun>,
    /// Present when this row is a coarsened supernode representing multiple
    /// collapsed commits. Omitted when `None` so uncoarsened rows stay
    /// byte-for-byte compatible with older payloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supernode: Option<super::SupernodeMetadata>,
}

/// Compact solved commit row without dense per-row `active_lanes` and
/// `active_lane_colors` vectors.
///
/// Stored alongside sorted [`LaneSegment`] intervals inside [`SolvedGraph`] so
/// binary encoding and viewport-sliced session caching avoid `O(N × width)`
/// per-row lane allocations.
#[derive(Debug, Clone, PartialEq)]
pub struct SolvedCommitRow {
    pub id: String,
    pub parent_ids: Vec<String>,
    pub summary: String,
    pub author_name: String,
    pub author_email: String,
    pub timestamp: i64,
    pub lane: u32,
    pub color_index: u32,
    pub connections: Vec<LaneConnection>,
    pub is_merge: bool,
    pub is_root: bool,
    pub is_mainline: bool,
    pub collapsed_run: Option<crate::graph::collapse::CollapsedLinearRun>,
    pub supernode: Option<super::SupernodeMetadata>,
}

impl SolvedCommitRow {
    /// Converts this compact row into a [`VisualCommitRow`] by attaching its
    /// materialized `active_lanes` and `active_lane_colors`.
    pub fn into_visual_row(
        self,
        active_lanes: Vec<u32>,
        active_lane_colors: Vec<u32>,
    ) -> VisualCommitRow {
        VisualCommitRow {
            id: self.id,
            parent_ids: self.parent_ids,
            summary: self.summary,
            author_name: self.author_name,
            author_email: self.author_email,
            timestamp: self.timestamp,
            lane: self.lane,
            color_index: self.color_index,
            active_lanes,
            active_lane_colors,
            connections: self.connections,
            is_merge: self.is_merge,
            is_root: self.is_root,
            is_mainline: self.is_mainline,
            collapsed_run: self.collapsed_run,
            supernode: self.supernode,
        }
    }

    /// Clones this compact row into a [`VisualCommitRow`] with the supplied
    /// `active_lanes` and `active_lane_colors`.
    pub fn to_visual_row(
        &self,
        active_lanes: Vec<u32>,
        active_lane_colors: Vec<u32>,
    ) -> VisualCommitRow {
        VisualCommitRow {
            id: self.id.clone(),
            parent_ids: self.parent_ids.clone(),
            summary: self.summary.clone(),
            author_name: self.author_name.clone(),
            author_email: self.author_email.clone(),
            timestamp: self.timestamp,
            lane: self.lane,
            color_index: self.color_index,
            active_lanes,
            active_lane_colors,
            connections: self.connections.clone(),
            is_merge: self.is_merge,
            is_root: self.is_root,
            is_mainline: self.is_mainline,
            collapsed_run: self.collapsed_run.clone(),
            supernode: self.supernode.clone(),
        }
    }
}

impl From<VisualCommitRow> for SolvedCommitRow {
    fn from(row: VisualCommitRow) -> Self {
        Self {
            id: row.id,
            parent_ids: row.parent_ids,
            summary: row.summary,
            author_name: row.author_name,
            author_email: row.author_email,
            timestamp: row.timestamp,
            lane: row.lane,
            color_index: row.color_index,
            connections: row.connections,
            is_merge: row.is_merge,
            is_root: row.is_root,
            is_mainline: row.is_mainline,
            collapsed_run: row.collapsed_run,
            supernode: row.supernode,
        }
    }
}

/// Compact output of [`LaneSolver`]: per-commit rows without dense
/// `active_lanes` / `active_lane_colors` paired with sorted, coalesced
/// [`LaneSegment`] lifecycle intervals emitted directly from Pass 2.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SolvedGraph {
    pub rows: Vec<SolvedCommitRow>,
    /// Contiguous `(start_row, end_row_excl, column, color)` lane intervals
    /// sorted by `(start_row, column)` ascending.
    pub segments: Vec<LaneSegment>,
    /// Total allocated column width (`max_lane + 1`, or `0` for an empty graph).
    pub width: u32,
}

impl SolvedGraph {
    /// Materializes dense [`VisualCommitRow`]s by sweeping `self.segments` once
    /// into per-row `active_lanes` and `active_lane_colors`, moving commit
    /// strings out of `self.rows` without cloning.
    pub fn into_visual_rows(self) -> Vec<VisualCommitRow> {
        let n = self.rows.len();
        if n == 0 {
            return Vec::new();
        }
        const NONE_SEG: usize = usize::MAX;
        let mut start_head: Vec<usize> = vec![NONE_SEG; n + 1];
        let mut start_next: Vec<usize> = vec![NONE_SEG; self.segments.len()];
        let mut end_head: Vec<usize> = vec![NONE_SEG; n + 1];
        let mut end_next: Vec<usize> = vec![NONE_SEG; self.segments.len()];
        let mut max_seg_col = 0usize;
        for (s, seg) in self.segments.iter().enumerate() {
            let sr = (seg.start_row as usize).min(n);
            start_next[s] = start_head[sr];
            start_head[sr] = s;
            let er = (seg.end_row_excl as usize).min(n);
            end_next[s] = end_head[er];
            end_head[er] = s;
            max_seg_col = max_seg_col.max(seg.column as usize);
        }

        let dense_width = (max_seg_col + 1).max(self.width as usize);
        let mut visual_rows = Vec::with_capacity(n);

        if dense_width <= 4096 {
            const INACTIVE_COL: u32 = u32::MAX;
            let mut active_color: Vec<u32> = vec![INACTIVE_COL; dense_width];
            let mut active_count: usize = 0;

            for (i, row) in self.rows.into_iter().enumerate() {
                let mut s = end_head[i];
                while s != NONE_SEG {
                    let col = self.segments[s].column as usize;
                    if active_color[col] != INACTIVE_COL {
                        active_color[col] = INACTIVE_COL;
                        active_count -= 1;
                    }
                    s = end_next[s];
                }
                let mut s = start_head[i];
                while s != NONE_SEG {
                    let col = self.segments[s].column as usize;
                    if active_color[col] == INACTIVE_COL {
                        active_count += 1;
                    }
                    active_color[col] = self.segments[s].color;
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
                visual_rows.push(row.into_visual_row(active_lanes, active_lane_colors));
            }
        } else {
            let mut active: BTreeMap<u32, u32> = BTreeMap::new();
            for (i, row) in self.rows.into_iter().enumerate() {
                let mut s = end_head[i];
                while s != NONE_SEG {
                    active.remove(&self.segments[s].column);
                    s = end_next[s];
                }
                let mut s = start_head[i];
                while s != NONE_SEG {
                    active.insert(self.segments[s].column, self.segments[s].color);
                    s = start_next[s];
                }
                let mut active_lanes = Vec::with_capacity(active.len());
                let mut active_lane_colors = Vec::with_capacity(active.len());
                for (&col, &lane_color) in &active {
                    active_lanes.push(col);
                    active_lane_colors.push(lane_color);
                }
                visual_rows.push(row.into_visual_row(active_lanes, active_lane_colors));
            }
        }

        visual_rows
    }

    /// Materializes dense [`VisualCommitRow`]s without consuming `self`.
    pub fn to_visual_rows(&self) -> Vec<VisualCommitRow> {
        self.clone().into_visual_rows()
    }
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

/// Prior column and palette color for a commit from a previous solve, used to
/// preserve visual lane continuity across incremental reloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LaneHint {
    pub column: u32,
    pub color: u32,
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
    /// Segment that spawned this segment from a merge row (if any).
    spawn_from: Option<usize>,
    /// Segment this segment closes into on its first-parent chain (if any).
    close_into: Option<usize>,
    /// Prior `(column, color)` inherited from a surviving commit in this
    /// segment during [`LaneSolver::solve_with_hints`].
    hint: Option<LaneHint>,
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
            spawn_from: None,
            close_into: None,
            hint: None,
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
    row_of: &FxHashMap<&str, usize>,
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
    row_of: &FxHashMap<&str, usize>,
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
    let mut row_of: FxHashMap<&str, usize> =
        FxHashMap::with_capacity_and_hasher(commits.len(), Default::default());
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
    pub fn solve(&mut self, commits: impl IntoCommitVec) -> Vec<VisualCommitRow> {
        self.solve_with_mainline(commits, &MainlineHint::default())
    }

    /// Solves the visual DAG layout for a topologically sorted list of
    /// commits, keeping the branch described by `hint` straight on column 0.
    ///
    /// When passed an owned `Vec<RawCommitNode>`, commit strings and parent
    /// vectors are moved directly into [`VisualCommitRow`] without cloning.
    pub fn solve_with_mainline(
        &mut self,
        commits: impl IntoCommitVec,
        hint: &MainlineHint,
    ) -> Vec<VisualCommitRow> {
        self.solve_with_hints(commits, hint, &HashMap::new())
    }

    /// Solves the visual DAG layout for a topologically sorted list of
    /// commits, keeping the branch described by `hint` straight on column 0
    /// and preserving prior columns and colors from `lane_hints` for surviving
    /// segments whenever free and consistent with mainline pinning.
    ///
    /// When passed an owned `Vec<RawCommitNode>`, commit strings and parent
    /// vectors are moved directly into [`VisualCommitRow`] without cloning.
    pub fn solve_with_hints(
        &mut self,
        commits: impl IntoCommitVec,
        hint: &MainlineHint,
        lane_hints: &HashMap<String, LaneHint>,
    ) -> Vec<VisualCommitRow> {
        self.solve_sparse_with_hints(commits, hint, lane_hints)
            .into_visual_rows()
    }

    /// Solves the DAG layout into a compact [`SolvedGraph`] without materializing
    /// dense per-row `active_lanes` / `active_lane_colors` vectors.
    pub fn solve_sparse(&mut self, commits: impl IntoCommitVec) -> SolvedGraph {
        self.solve_sparse_with_mainline(commits, &MainlineHint::default())
    }

    /// Solves the DAG layout into a compact [`SolvedGraph`] with a pinned
    /// [`MainlineHint`].
    pub fn solve_sparse_with_mainline(
        &mut self,
        commits: impl IntoCommitVec,
        hint: &MainlineHint,
    ) -> SolvedGraph {
        self.solve_sparse_with_hints(commits, hint, &HashMap::new())
    }

    /// Solves the DAG layout into a compact [`SolvedGraph`] with a pinned
    /// [`MainlineHint`] and cross-reload `lane_hints`, emitting sorted, coalesced
    /// [`LaneSegment`] intervals directly from Pass 2.
    pub fn solve_sparse_with_hints(
        &mut self,
        commits: impl IntoCommitVec,
        hint: &MainlineHint,
        lane_hints: &HashMap<String, LaneHint>,
    ) -> SolvedGraph {
        let commits = commits.into_commit_vec();
        let n = commits.len();
        if n == 0 {
            return SolvedGraph::default();
        }
        let window_end = n - 1;
        const NONE_SEG: usize = usize::MAX;

        // ---- Pass 0 & Pass 1 (scoped so `row_of` releases its borrow on `commits`).
        let mut segments: Vec<Segment> = Vec::new();
        let mut seg_of_row: Vec<usize> = vec![0; n];
        let mut conn_specs_flat: Vec<ConnSpec> = Vec::with_capacity(n);
        let mut conn_offsets: Vec<usize> = Vec::with_capacity(n + 1);
        conn_offsets.push(0);

        {
            // First occurrence wins: a later duplicate id is corrupt input and
            // must not steal endpoints from the earlier row.
            let mut row_of: FxHashMap<&str, usize> =
                FxHashMap::with_capacity_and_hasher(n, Default::default());
            for (idx, commit) in commits.iter().enumerate() {
                if commit.id.is_empty() {
                    continue;
                }
                row_of.entry(commit.id.as_str()).or_insert(idx);
            }

            // ---- Pass 0: reserve the mainline. --------------------------
            // Every commit on the pinned chain is claimed for segment 0 before
            // any row is walked, so no feature chain reaching a main ancestor
            // first in row order can take ownership of it.
            //
            // Row-indexed reservation table: every reservation targets an
            // in-window first-occurrence row strictly below the reserving row
            // (or on the pre-claimed mainline chain), so indexing by row
            // avoids all hashing/rehashing in Pass 0 and Pass 1.
            let mut pending: Vec<usize> = vec![NONE_SEG; n];
            let mut pending_count: usize = 0;
            {
                let chain = mainline_chain(&commits, &row_of, hint);
                let tip = chain[0];
                let mut mainline = Segment::new(0, tip, tip);
                mainline.pinned = true;
                segments.push(mainline);
                debug_assert_eq!(segments.len() - 1, MAINLINE_SEGMENT);
                for &row in &chain {
                    if pending[row] == NONE_SEG {
                        pending_count += 1;
                    }
                    pending[row] = MAINLINE_SEGMENT;
                }
            }

            // ---- Pass 1: build segments and flat connection specs. ------
            for (i, commit) in commits.iter().enumerate() {
                let seg_id = if pending[i] != NONE_SEG {
                    let seg = pending[i];
                    pending[i] = NONE_SEG;
                    pending_count -= 1;
                    seg
                } else {
                    segments.push(Segment::new(i, i, i));
                    segments.len() - 1
                };
                seg_of_row[i] = seg_id;
                segments[seg_id].last_row = i;
                if seg_id != MAINLINE_SEGMENT
                    && segments[seg_id].hint.is_none()
                    && !lane_hints.is_empty()
                {
                    if let Some(&prior) = lane_hints.get(commit.id.as_str()) {
                        segments[seg_id].hint = Some(prior);
                    }
                }

                // Does this segment's chain continue below this commit? Set by a
                // live first parent (continuation or close); when the first
                // parent is dead (empty / ghost / malformed), the first unowned
                // merged-in parent inherits the column instead, so a merge whose
                // mainline left the window still draws compactly straight down.
                // The mainline itself never inherits: its rail means "main's own
                // first-parent history", so it ends with a stub instead.
                let mut continues_below = false;

                for (k, parent_id) in commit.parent_ids.iter().enumerate() {
                    let target_row = if parent_id.is_empty() {
                        None
                    } else {
                        row_of.get(parent_id.as_str()).copied().filter(|&r| r > i)
                    };
                    let Some(parent_row) = target_row else {
                        conn_specs_flat.push(ConnSpec::Dangling);
                        continue;
                    };

                    if k == 0 {
                        let existing = pending[parent_row];
                        if existing != NONE_SEG && existing != seg_id {
                            // Another segment already reserved this parent:
                            // this chain ends here and its connector descends
                            // to the owner's row, keeping the column busy
                            // until then.
                            conn_specs_flat.push(ConnSpec::Edge {
                                segment: existing,
                                target_row: parent_row,
                            });
                            let seg = &mut segments[seg_id];
                            seg.close_target = Some(
                                seg.close_target
                                    .map_or(parent_row, |cur: usize| cur.max(parent_row)),
                            );
                            if seg.close_into.is_none() {
                                seg.close_into = Some(existing);
                            }
                        } else if existing == seg_id {
                            // Pre-claimed by this very segment (the mainline
                            // chain): straight continuation, nothing to
                            // reserve.
                            conn_specs_flat.push(ConnSpec::Edge {
                                segment: seg_id,
                                target_row: parent_row,
                            });
                        } else {
                            pending[parent_row] = seg_id;
                            pending_count += 1;
                            conn_specs_flat.push(ConnSpec::Edge {
                                segment: seg_id,
                                target_row: parent_row,
                            });
                        }
                        continues_below = true;
                    } else if pending[parent_row] != NONE_SEG {
                        conn_specs_flat.push(ConnSpec::Edge {
                            segment: pending[parent_row],
                            target_row: parent_row,
                        });
                    } else if !continues_below && seg_id != MAINLINE_SEGMENT {
                        // Dead first parent: this live merged-in parent continues
                        // the segment in place, straight down the same column.
                        pending[parent_row] = seg_id;
                        pending_count += 1;
                        conn_specs_flat.push(ConnSpec::Edge {
                            segment: seg_id,
                            target_row: parent_row,
                        });
                        continues_below = true;
                    } else {
                        // A genuinely new branch peels off this merge: born at
                        // the merge row (the connector occupies its column from
                        // here), visible in active_lanes from the row below.
                        let mut spawned_seg = Segment::new(i, i + 1, parent_row);
                        spawned_seg.spawn_from = Some(seg_id);
                        segments.push(spawned_seg);
                        let spawned = segments.len() - 1;
                        pending[parent_row] = spawned;
                        pending_count += 1;
                        conn_specs_flat.push(ConnSpec::Edge {
                            segment: spawned,
                            target_row: parent_row,
                        });
                    }
                }
                conn_offsets.push(conn_specs_flat.len());
            }
            debug_assert_eq!(
                pending_count, 0,
                "every reservation targets an in-window row and must be consumed"
            );
        }

        // Stub padding: a dangling edge on a segment's LAST commit protrudes
        // into the row below; keep the column reserved for it.
        for i in 0..n {
            let specs = &conn_specs_flat[conn_offsets[i]..conn_offsets[i + 1]];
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
        // row), so creation order IS the sweep order.
        //
        // When `lane_hints` is non-empty, surviving non-mainline segments with
        // a valid prior column claim their prior columns first (Phase 2a) so
        // newly introduced branches above them cannot cascade-displace
        // unaffected segments. Remaining segments (Phase 2b) are then placed
        // in birth order into the free column that minimizes horizontal edge
        // crossings against currently active segments, breaking ties
        // deterministically by lowest column index.
        //
        // When `lane_hints` is empty, Phase 2a is a no-op and Phase 2b picks
        // only from `free` (expanding `width` only when `free` is empty),
        // preserving optimal interval-graph peak width while minimizing
        // horizontal edge crossings.
        let mut width: u32 = 1;
        {
            let seg_count = segments.len();
            let mut allocated = vec![false; seg_count];
            // Mainline is always pinned to MAINLINE_COLUMN for the whole window.
            segments[MAINLINE_SEGMENT].column = MAINLINE_COLUMN;
            allocated[MAINLINE_SEGMENT] = true;

            // Per-column sorted placed segment indices (kept in ascending
            // `alloc_from` order and pairwise disjoint in `[alloc_from, alloc_until]`).
            // Tracks both Phase 2a hinted placements and Phase 2b placements so
            // crossing costs can be scored against exact occupancy at each
            // anchor's own row (`alloc_from` for spawns, `close_target` for closes).
            let mut placed_cols: Vec<Vec<usize>> = vec![vec![MAINLINE_SEGMENT]];

            // Per-column sorted disjoint intervals `(alloc_from, alloc_until)`
            // reserved by Phase 2a hinted segments.
            let mut hinted_intervals: HashMap<u32, Vec<(usize, usize)>> = HashMap::new();
            if !lane_hints.is_empty() {
                for (s, seg) in segments.iter_mut().enumerate().skip(1) {
                    let Some(prior) = seg.hint else {
                        continue;
                    };
                    if prior.column == MAINLINE_COLUMN
                        || (prior.column as usize) > seg_count.saturating_add(64)
                    {
                        continue;
                    }
                    let start = seg.alloc_from;
                    let until = seg.alloc_until(window_end);
                    let intervals = hinted_intervals.entry(prior.column).or_default();
                    let overlaps = intervals
                        .last()
                        .is_some_and(|&(_, prev_until)| prev_until >= start);
                    if !overlaps {
                        intervals.push((start, until));
                        seg.column = prior.column;
                        allocated[s] = true;
                        width = width.max(prior.column.saturating_add(1));
                        if placed_cols.len() < width as usize {
                            placed_cols.resize_with(width as usize, Vec::new);
                        }
                        placed_cols[prior.column as usize].push(s);
                    }
                }
            }

            let mut free: BTreeSet<u32> = BTreeSet::new();
            let mut busy: BinaryHeap<Reverse<(usize, u32)>> = BinaryHeap::new();
            // Mainline holds column 0 for the whole window.
            busy.push(Reverse((
                segments[MAINLINE_SEGMENT].alloc_until(window_end),
                MAINLINE_COLUMN,
            )));
            if !hinted_intervals.is_empty() {
                // Any column in 1..width not yet active starts in `free`
                // (conflict checks against `hinted_intervals` guard its spans).
                for col in 1..width {
                    free.insert(col);
                }
            }

            // Unhinted segments whose `close_into` target had not yet been
            // allocated when the segment was born; refined once all columns exist.
            let mut deferred_close: Vec<usize> = Vec::new();

            for s in 1..seg_count {
                let start = segments[s].alloc_from;
                let until = segments[s].alloc_until(window_end);
                while let Some(&Reverse((exp_until, column))) = busy.peek() {
                    if exp_until < start {
                        busy.pop();
                        free.insert(column);
                    } else {
                        break;
                    }
                }

                if allocated[s] {
                    let column = segments[s].column;
                    free.remove(&column);
                    busy.push(Reverse((until, column)));
                    continue;
                }

                // Collect `(anchor_column, check_row)` pairs for crossing-aware
                // selection: `spawn_from` crosses at `alloc_from`, while
                // `close_into` crosses at `close_target`.
                let mut anchors = [(0u32, 0usize); 2];
                let mut anchor_len = 0usize;
                if let Some(p) = segments[s].spawn_from {
                    if allocated[p] {
                        anchors[anchor_len] = (segments[p].column, start);
                        anchor_len += 1;
                    }
                }
                if let Some(t) = segments[s].close_into {
                    if allocated[t] {
                        let close_row = segments[s].close_target.unwrap_or(segments[s].last_row);
                        anchors[anchor_len] = (segments[t].column, close_row);
                        anchor_len += 1;
                    } else {
                        deferred_close.push(s);
                    }
                }
                let anchors = &anchors[..anchor_len];

                let column = choose_free_column(
                    &free,
                    &placed_cols,
                    &segments,
                    window_end,
                    &hinted_intervals,
                    anchors,
                    start,
                    until,
                );
                let column = match column {
                    Some(c) => {
                        free.remove(&c);
                        c
                    }
                    None => {
                        let c = width;
                        width += 1;
                        placed_cols.push(Vec::new());
                        c
                    }
                };
                segments[s].column = column;
                allocated[s] = true;
                insert_placed_segment(&mut placed_cols[column as usize], s, &segments);
                busy.push(Reverse((until, column)));
            }

            // Bounded, deterministic refinement for segments whose `close_into`
            // target was unallocated at birth. Only relocates into existing
            // free columns in `1..width` (preserving optimal peak width) and
            // never moves Phase 2a hinted segments or overlaps `placed_cols`.
            if !deferred_close.is_empty() {
                const MAX_REFINEMENT_PASSES: usize = 2;
                for _pass in 0..MAX_REFINEMENT_PASSES {
                    let mut moved_any = false;
                    for &s in &deferred_close {
                        let cur_col = segments[s].column;
                        let start = segments[s].alloc_from;
                        let until = segments[s].alloc_until(window_end);

                        let mut anchors = [(0u32, 0usize); 2];
                        let mut anchor_len = 0usize;
                        if let Some(p) = segments[s].spawn_from {
                            anchors[anchor_len] = (segments[p].column, start);
                            anchor_len += 1;
                        }
                        if let Some(t) = segments[s].close_into {
                            let close_row =
                                segments[s].close_target.unwrap_or(segments[s].last_row);
                            anchors[anchor_len] = (segments[t].column, close_row);
                            anchor_len += 1;
                        }
                        if anchor_len == 0 {
                            continue;
                        }
                        let anchors = &anchors[..anchor_len];

                        let cur_cost = crossing_cost_at_rows(
                            cur_col,
                            anchors,
                            &placed_cols,
                            &segments,
                            window_end,
                        );
                        if cur_cost == 0 {
                            continue;
                        }

                        let mut best: Option<(usize, u32)> = None;
                        let mut consider = |cand: u32| {
                            if cand == MAINLINE_COLUMN || cand == cur_col || cand >= width {
                                return;
                            }
                            if col_overlaps(
                                &placed_cols[cand as usize],
                                &segments,
                                window_end,
                                start,
                                until,
                            ) {
                                return;
                            }
                            let cost = crossing_cost_at_rows(
                                cand,
                                anchors,
                                &placed_cols,
                                &segments,
                                window_end,
                            );
                            if cost < cur_cost {
                                match best {
                                    None => best = Some((cost, cand)),
                                    Some((best_cost, best_col))
                                        if cost < best_cost
                                            || (cost == best_cost && cand < best_col) =>
                                    {
                                        best = Some((cost, cand));
                                    }
                                    _ => {}
                                }
                            }
                        };

                        if width <= 64 {
                            for cand in 1..width {
                                consider(cand);
                            }
                        } else {
                            for cand in 1..64.min(width) {
                                consider(cand);
                            }
                            for &(anchor_col, _) in anchors {
                                let lo = anchor_col.saturating_sub(16).max(1);
                                let hi = anchor_col.saturating_add(16).min(width - 1);
                                for cand in lo..=hi {
                                    consider(cand);
                                }
                            }
                        }

                        if let Some((_, best_col)) = best {
                            remove_placed_segment(&mut placed_cols[cur_col as usize], s);
                            insert_placed_segment(
                                &mut placed_cols[best_col as usize],
                                s,
                                &segments,
                            );
                            segments[s].column = best_col;
                            moved_any = true;
                        }
                    }
                    if !moved_any {
                        break;
                    }
                }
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
        {
            /// Rows between a column's previous occupant ending and its next
            /// beginning under which the two still read as one line.
            const ADJACENT_REUSE_ROWS: usize = 2;
            let palette = self.palette_size as usize;
            let mainline_color = MAINLINE_COLOR % self.palette_size;
            let mut hinted_color_intervals: Vec<Vec<(usize, usize)>> = vec![Vec::new(); palette];
            let mut color_reserved = vec![false; segments.len()];
            if !lane_hints.is_empty() {
                for (s, seg) in segments.iter_mut().enumerate().skip(1) {
                    let Some(prior) = seg.hint else {
                        continue;
                    };
                    if (prior.color as usize) >= palette || prior.color == mainline_color {
                        continue;
                    }
                    let start = seg.alloc_from;
                    let until = seg.alloc_until(window_end);
                    let intervals = &mut hinted_color_intervals[prior.color as usize];
                    let overlaps = intervals
                        .last()
                        .is_some_and(|&(_, prev_until)| prev_until >= start);
                    if !overlaps {
                        intervals.push((start, until));
                        seg.color = prior.color;
                        color_reserved[s] = true;
                    }
                }
            }
            let mut in_use = vec![0u32; palette];
            let mut expiry: BinaryHeap<Reverse<(usize, u32)>> = BinaryHeap::new();
            let mut cursor: usize = MAINLINE_COLOR as usize;
            // Per column: (alloc_until, color) of its latest occupant so far.
            // Allocation order is start order, so this IS the predecessor.
            let mut column_history: Vec<Option<(usize, u32)>> = vec![None; width as usize];
            for (s, seg) in segments.iter_mut().enumerate() {
                let start = seg.alloc_from;
                let until = seg.alloc_until(window_end);
                while let Some(&Reverse((exp_until, color))) = expiry.peek() {
                    if exp_until < start {
                        expiry.pop();
                        in_use[color as usize] = in_use[color as usize].saturating_sub(1);
                    } else {
                        break;
                    }
                }
                let avoid = column_history[seg.column as usize].and_then(|(prev_until, color)| {
                    (start <= prev_until.saturating_add(ADJACENT_REUSE_ROWS)).then_some(color)
                });
                let chosen = if color_reserved[s] {
                    seg.color
                } else {
                    let color_free_of_hints = |cand: usize| -> bool {
                        !intervals_overlap(&hinted_color_intervals[cand], start, until)
                    };
                    let mut chosen = (cursor % palette) as u32;
                    let mut found = false;
                    for step in 0..palette {
                        let candidate = (cursor + step) % palette;
                        if in_use[candidate] == 0
                            && avoid != Some(candidate as u32)
                            && color_free_of_hints(candidate)
                        {
                            chosen = candidate as u32;
                            found = true;
                            break;
                        }
                    }
                    if !found {
                        for step in 0..palette {
                            let candidate = (cursor + step) % palette;
                            if in_use[candidate] == 0 && avoid != Some(candidate as u32) {
                                chosen = candidate as u32;
                                found = true;
                                break;
                            }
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
                    chosen
                };
                seg.color = chosen;
                cursor = (chosen as usize + 1) % palette;
                in_use[chosen as usize] += 1;
                expiry.push(Reverse((until, chosen)));
                column_history[seg.column as usize] = Some((until, chosen));
            }
        }
        debug_assert_eq!(
            segments[MAINLINE_SEGMENT].color,
            MAINLINE_COLOR % self.palette_size
        );

        // ---- Pass 3: emit compact rows + sparse LaneSegments. -----------
        // Emit sorted, coalesced `LaneSegment` intervals directly from Pass 2
        // segments without allocating per-row `active_lanes` / `active_lane_colors`.
        // Because segments are in ascending `alloc_from` order and intervals on
        // each column are pairwise disjoint, consecutive segments on the same
        // column appear in ascending `start_row` order and can be coalesced in
        // O(1) when touching with the same color.
        let mut lane_segments: Vec<LaneSegment> = Vec::with_capacity(segments.len());
        let mut last_seg_for_col: Vec<usize> = vec![NONE_SEG; width as usize];
        for seg in &segments {
            let start_row = seg.visual_from.min(n) as u32;
            let end_row_excl = (seg.last_row + 1).min(n) as u32;
            if start_row >= end_row_excl {
                continue;
            }
            let col = seg.column;
            let color = seg.color;
            let prev_idx = last_seg_for_col[col as usize];
            if prev_idx != NONE_SEG
                && lane_segments[prev_idx].end_row_excl == start_row
                && lane_segments[prev_idx].color == color
            {
                lane_segments[prev_idx].end_row_excl = end_row_excl;
            } else {
                let idx = lane_segments.len();
                lane_segments.push(LaneSegment {
                    start_row,
                    end_row_excl,
                    column: col,
                    color,
                });
                last_seg_for_col[col as usize] = idx;
            }
        }
        lane_segments.sort_unstable_by_key(|s| (s.start_row, s.column));

        let mut solved_rows = Vec::with_capacity(n);
        for (i, commit) in commits.into_iter().enumerate() {
            let seg = &segments[seg_of_row[i]];
            let lane = seg.column;
            let color = seg.color;

            let specs = &conn_specs_flat[conn_offsets[i]..conn_offsets[i + 1]];
            let mut connections = Vec::with_capacity(specs.len());
            for (k, spec) in specs.iter().enumerate() {
                connections.push(match spec {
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
                    } => LaneConnection {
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
                    },
                });
            }

            let is_merge = commit.parent_ids.len() > 1;
            let is_root = commit.parent_ids.is_empty();
            solved_rows.push(SolvedCommitRow {
                id: commit.id,
                parent_ids: commit.parent_ids,
                summary: commit.summary,
                author_name: commit.author_name,
                author_email: commit.author_email,
                timestamp: commit.timestamp,
                lane,
                color_index: color,
                connections,
                is_merge,
                is_root,
                is_mainline: seg_of_row[i] == MAINLINE_SEGMENT,
                collapsed_run: None,
                supernode: None,
            });
        }

        SolvedGraph {
            rows: solved_rows,
            segments: lane_segments,
            width,
        }
    }
}

/// Inserts segment `s` into `col_segs`, maintaining ascending `alloc_from` order.
#[inline]
fn insert_placed_segment(col_segs: &mut Vec<usize>, s: usize, segments: &[Segment]) {
    let start = segments[s].alloc_from;
    if col_segs
        .last()
        .is_none_or(|&last| segments[last].alloc_from <= start)
    {
        col_segs.push(s);
    } else {
        let pos = col_segs.partition_point(|&other| segments[other].alloc_from < start);
        col_segs.insert(pos, s);
    }
}

/// Removes segment `s` from `col_segs`.
#[inline]
fn remove_placed_segment(col_segs: &mut Vec<usize>, s: usize) {
    if let Some(pos) = col_segs.iter().rposition(|&other| other == s) {
        col_segs.remove(pos);
    }
}

/// Returns true if any segment placed on a column overlaps `[start, until]`.
#[inline]
fn col_overlaps(
    col_segs: &[usize],
    segments: &[Segment],
    window_end: usize,
    start: usize,
    until: usize,
) -> bool {
    let idx = col_segs.partition_point(|&s| segments[s].alloc_until(window_end) < start);
    col_segs
        .get(idx)
        .is_some_and(|&s| segments[s].alloc_from <= until)
}

/// Returns true if a column has a visually active lane on `row`.
#[inline]
fn col_active_at(col_segs: &[usize], segments: &[Segment], window_end: usize, row: usize) -> bool {
    let idx = col_segs.partition_point(|&s| segments[s].alloc_until(window_end) < row);
    col_segs.get(idx).is_some_and(|&s| {
        let seg = &segments[s];
        seg.visual_from <= row && row <= seg.last_row
    })
}

/// Counts horizontal crossings for placing a segment on `col` across all
/// `(anchor_col, check_row)` pairs using exact visual occupancy at each
/// anchor's own row.
fn crossing_cost_at_rows(
    col: u32,
    anchors: &[(u32, usize)],
    placed_cols: &[Vec<usize>],
    segments: &[Segment],
    window_end: usize,
) -> usize {
    let mut cost = 0usize;
    for &(anchor_col, check_row) in anchors {
        let lo = col.min(anchor_col) as usize;
        let hi = col.max(anchor_col) as usize;
        if lo + 1 < hi {
            let hi_clamped = hi.min(placed_cols.len());
            for col_segs in &placed_cols[(lo + 1)..hi_clamped] {
                if col_active_at(col_segs, segments, window_end, check_row) {
                    cost += 1;
                }
            }
        }
    }
    cost
}

/// Returns true if any sorted disjoint interval `(a, b)` in `intervals`
/// overlaps `[start, until]`.
fn intervals_overlap(intervals: &[(usize, usize)], start: usize, until: usize) -> bool {
    let idx = intervals.partition_point(|&(_, end)| end < start);
    intervals
        .get(idx)
        .is_some_and(|&(other_start, _)| other_start <= until)
}

/// Picks a free column for a segment spanning `[start, until]` that does not
/// collide with any pre-assigned hinted interval on that column and minimizes
/// horizontal edge crossings against visual occupancy at each anchor's own row
/// (`alloc_from` for spawns, `close_target` for closes), breaking ties
/// deterministically by lowest column index.
#[allow(clippy::too_many_arguments)]
fn choose_free_column(
    free: &BTreeSet<u32>,
    placed_cols: &[Vec<usize>],
    segments: &[Segment],
    window_end: usize,
    hinted_intervals: &HashMap<u32, Vec<(usize, usize)>>,
    anchors: &[(u32, usize)],
    start: usize,
    until: usize,
) -> Option<u32> {
    if free.is_empty() {
        return None;
    }
    let is_usable = |col: u32| -> bool {
        hinted_intervals
            .get(&col)
            .is_none_or(|intervals| !intervals_overlap(intervals, start, until))
    };
    if free.len() == 1 {
        let &col = free.iter().next().expect("non-empty free set");
        return is_usable(col).then_some(col);
    }
    if anchors.is_empty() {
        return free.iter().copied().find(|&c| is_usable(c));
    }

    // For typical widths (<= 128), precompute per-anchor active-column prefix
    // sums on the stack so evaluating every free candidate is O(1).
    let width = placed_cols.len();
    let use_prefix = width <= 128;
    let mut prefix = [[0u32; 129]; 2];
    if use_prefix {
        for (a_idx, &(_, check_row)) in anchors.iter().enumerate() {
            let row_prefix = &mut prefix[a_idx];
            let mut acc = 0u32;
            row_prefix[0] = 0;
            for (c, col_segs) in placed_cols.iter().enumerate() {
                if col_active_at(col_segs, segments, window_end, check_row) {
                    acc += 1;
                }
                row_prefix[c + 1] = acc;
            }
        }
    }

    let crossing_cost = |col: u32| -> usize {
        if use_prefix {
            let mut cost = 0usize;
            for (a_idx, &(anchor_col, _)) in anchors.iter().enumerate() {
                let lo = col.min(anchor_col) as usize;
                let hi = (col.max(anchor_col) as usize).min(width);
                if lo + 1 < hi {
                    cost += (prefix[a_idx][hi] - prefix[a_idx][lo + 1]) as usize;
                }
            }
            cost
        } else {
            crossing_cost_at_rows(col, anchors, placed_cols, segments, window_end)
        }
    };

    let mut best: Option<(usize, u32)> = None;
    let mut consider = |col: u32| {
        if !is_usable(col) {
            return;
        }
        let cost = crossing_cost(col);
        match best {
            None => best = Some((cost, col)),
            Some((best_cost, best_col))
                if cost < best_cost || (cost == best_cost && col < best_col) =>
            {
                best = Some((cost, col));
            }
            _ => {}
        }
    };

    if free.len() <= 64 {
        for &col in free {
            consider(col);
        }
    } else {
        if let Some(&first) = free.iter().next() {
            consider(first);
        }
        for &(anchor_col, _) in anchors {
            if let Some(&left) = free.range(..anchor_col).next_back() {
                consider(left);
            }
            if let Some(&right) = free.range(anchor_col..).next() {
                consider(right);
            }
        }
        if best.is_none() {
            return free.iter().copied().find(|&c| is_usable(c));
        }
    }
    best.map(|(_, col)| col)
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
        let rows = solver.solve(hole_then_merge_commits());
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

    /// Passing an owned `Vec<RawCommitNode>` to `solve_with_mainline` moves
    /// every commit string and parent vector buffer directly into
    /// `VisualCommitRow` without cloning heap allocations.
    #[test]
    fn test_solve_with_mainline_moves_strings_without_cloning() {
        let commits = vec![
            make_commit("c2", vec!["c1"]),
            make_commit("c1", vec!["c0"]),
            make_commit("c0", vec![]),
        ];
        let orig_ptrs: Vec<_> = commits
            .iter()
            .map(|c| {
                (
                    c.id.as_ptr(),
                    c.summary.as_ptr(),
                    c.author_name.as_ptr(),
                    c.author_email.as_ptr(),
                    c.parent_ids.as_ptr(),
                )
            })
            .collect();

        let rows = LaneSolver::new(12).solve_with_mainline(commits, &MainlineHint::default());
        assert_eq!(rows.len(), orig_ptrs.len());
        for (i, (row, ptrs)) in rows.iter().zip(orig_ptrs.iter()).enumerate() {
            assert_eq!(row.id.as_ptr(), ptrs.0, "row {i} id was cloned");
            assert_eq!(row.summary.as_ptr(), ptrs.1, "row {i} summary was cloned");
            assert_eq!(
                row.author_name.as_ptr(),
                ptrs.2,
                "row {i} author_name was cloned"
            );
            assert_eq!(
                row.author_email.as_ptr(),
                ptrs.3,
                "row {i} author_email was cloned"
            );
            assert_eq!(
                row.parent_ids.as_ptr(),
                ptrs.4,
                "row {i} parent_ids was cloned"
            );
        }
    }
}
