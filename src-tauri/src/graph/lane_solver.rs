// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::binary::LaneSegment;
use super::{CollapsedLinearRun, SupernodeMetadata};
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

/// Lightweight view over a previously solved commit row used to borrow
/// `(lane, color_index)` hints without allocating a `HashMap<String, LaneHint>`.
pub trait LaneRowHint {
    fn commit_id(&self) -> &str;
    fn lane_hint(&self) -> LaneHint;
}

impl LaneRowHint for VisualCommitRow {
    #[inline]
    fn commit_id(&self) -> &str {
        self.id.as_str()
    }

    #[inline]
    fn lane_hint(&self) -> LaneHint {
        LaneHint {
            column: self.lane,
            color: self.color_index,
        }
    }
}

impl LaneRowHint for SolvedCommitRow {
    #[inline]
    fn commit_id(&self) -> &str {
        self.id.as_str()
    }

    #[inline]
    fn lane_hint(&self) -> LaneHint {
        LaneHint {
            column: self.lane,
            color: self.color_index,
        }
    }
}

impl LaneRowHint for &SolvedCommitRow {
    #[inline]
    fn commit_id(&self) -> &str {
        self.id.as_str()
    }

    #[inline]
    fn lane_hint(&self) -> LaneHint {
        LaneHint {
            column: self.lane,
            color: self.color_index,
        }
    }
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
/// The column HEAD's own commits are pinned to under a [`LanePolicy`] that names
/// a HEAD off the mainline.
pub const HEAD_COLUMN: u32 = 1;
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

/// Where the graph's branches are placed beside the mainline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaneLayout {
    /// As few columns and crossings as the solver can find, kept across reloads.
    #[default]
    Compact,
    /// HEAD's own commits in [`HEAD_COLUMN`], then local branches, then the
    /// rest: a [`LanePolicy`].
    HeadBesideMain,
}

/// What kind of ref names a branch, best first: the order a [`LanePolicy`]
/// hands out columns in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum RefPriority {
    Local,
    Remote,
    Tag,
    Other,
    /// No ref points at the branch: merged history.
    #[default]
    Unlabeled,
}

/// Placement by what a branch is rather than by what draws fewest crossings.
///
/// The default (empty) policy is no policy: the solver places branches as it
/// does without one. A policy pins HEAD's first-parent chain, down to where it
/// meets the mainline, to [`HEAD_COLUMN`] for the whole window (nothing is
/// pinned when HEAD is unborn, outside the window or on the mainline), and
/// gives every other branch the lowest column free for its whole life, taking
/// them by [`RefPriority`], then newest first. Prior lanes are not consulted,
/// so a page is laid out the same however it was reached.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct LanePolicy {
    pub head_tip: Option<String>,
    /// The best priority of the refs on each commit.
    pub tip_priorities: BTreeMap<String, RefPriority>,
}

impl LanePolicy {
    pub fn is_empty(&self) -> bool {
        self.head_tip.is_none() && self.tip_priorities.is_empty()
    }
}

/// Prior column and palette color for a commit from a previous solve, used to
/// preserve visual lane continuity across incremental reloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LaneHint {
    pub column: u32,
    pub color: u32,
}

/// Maximum number of cached suffix rows inspected when searching for active-lane
/// convergence during [`LaneSolver::solve_incremental_prefix`]. Updates whose
/// attachments or displaced segments exceed this budget fall back automatically
/// to a full [`LaneSolver::solve_with_hints`] pass.
pub const MAX_PREFIX_CONVERGENCE_ROWS: usize = 2_048;

/// Compact solver frontier metadata captured during a full or incremental solve.
///
/// Retained alongside a [`crate::graph::SolvedGraphSession`] so incremental
/// prefix re-solves can verify palette compatibility and track peak lane width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SolverFrontier {
    pub palette_size: u32,
    pub max_lane: u32,
}

/// Output of a converged [`LaneSolver::solve_incremental_prefix`] pass.
#[derive(Debug, Clone)]
pub struct PrefixSolveResult {
    /// Newly solved rows covering `new_prefix ++ cached_rows[replaced_old_prefix..converged_at_old_row]`.
    pub prefix_rows: Vec<VisualCommitRow>,
    /// Number of newly prepended/condensed prefix rows (`new_prefix.len()`).
    pub added_count: usize,
    /// Number of leading rows in `cached_rows` replaced by `new_prefix`
    /// (`0` for uncoarsened prefix prepends; `cut_row` for condensed boundary splices).
    pub replaced_old_prefix: usize,
    /// Row index in `cached_rows` where active lanes and boundary reservations
    /// converged; `cached_rows[converged_at_old_row..kept_suffix_end]` is reused
    /// verbatim with shifted row indices.
    pub converged_at_old_row: usize,
    /// Exclusive upper bound in `cached_rows` retained after `max_commits` truncation.
    pub kept_suffix_end: usize,
    /// Updated frontier metadata for the combined graph.
    pub frontier: SolverFrontier,
}

trait LaneHintLookup {
    fn is_empty(&self) -> bool;
    fn get_hint(&self, id: &str) -> Option<LaneHint>;
}

impl LaneHintLookup for HashMap<String, LaneHint> {
    #[inline]
    fn is_empty(&self) -> bool {
        HashMap::is_empty(self)
    }

    #[inline]
    fn get_hint(&self, id: &str) -> Option<LaneHint> {
        self.get(id).copied()
    }
}

impl LaneHintLookup for FxHashMap<&str, LaneHint> {
    #[inline]
    fn is_empty(&self) -> bool {
        FxHashMap::is_empty(self)
    }

    #[inline]
    fn get_hint(&self, id: &str) -> Option<LaneHint> {
        self.get(id).copied()
    }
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
    policy: LanePolicy,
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
    /// The mainline, or HEAD's chain under a [`LanePolicy`]: its column is
    /// reserved for the whole window, so no other branch is ever drawn on it —
    /// above its tip, below its root, or in any hole between its commits.
    pinned: bool,
    /// Segment that spawned this segment from a merge row (if any).
    spawn_from: Option<usize>,
    /// Segment this segment closes into on its first-parent chain (if any).
    close_into: Option<usize>,
    /// Prior `(column, color)` inherited from a surviving commit in this
    /// segment during [`LaneSolver::solve_with_hints`].
    hint: Option<LaneHint>,
    /// Deterministic segment-local seed derived from the segment's first commit
    /// ID, used for stateless non-mainline coloring when the palette saturates.
    color_seed: u64,
    /// Best ref priority and newest commit time of the segment's own commits.
    /// Read, and kept up to date, only under a [`LanePolicy`].
    priority: RefPriority,
    newest: i64,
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
            color_seed: 0,
            priority: RefPriority::Unlabeled,
            newest: i64::MIN,
            column: 0,
            color: 0,
        }
    }

    fn with_color_seed(mut self, commit_id: &str) -> Self {
        self.color_seed = segment_color_seed(commit_id);
        self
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

/// Rows of HEAD's first-parent chain above the mainline, tip first: what a
/// [`LanePolicy`] pins to [`HEAD_COLUMN`]. Empty when HEAD is not named, not in
/// the window or on the mainline. `on_mainline` answers by row.
fn head_chain(
    commits: &[RawCommitNode],
    row_of: &FxHashMap<&str, usize>,
    head_tip: Option<&str>,
    on_mainline: impl Fn(usize) -> bool,
) -> Vec<usize> {
    let Some(&head) = head_tip
        .filter(|id| !id.is_empty())
        .and_then(|id| row_of.get(id))
    else {
        return Vec::new();
    };
    let mut chain = first_parent_chain(commits, row_of, head);
    if let Some(meets) = chain.iter().position(|&row| on_mainline(row)) {
        chain.truncate(meets);
    }
    chain
}

/// The ids of HEAD's chain a [`LanePolicy`] pins for `commits`, tip first.
///
/// For the same caller as [`mainline_chain_ids`], and for the same reason: a
/// filter that drops HEAD's tip moves the pin to the first commit it kept.
pub fn head_chain_ids(
    commits: &[RawCommitNode],
    hint: &MainlineHint,
    head_tip: Option<&str>,
) -> Vec<String> {
    if commits.is_empty() || head_tip.is_none() {
        return Vec::new();
    }
    let mut row_of: FxHashMap<&str, usize> =
        FxHashMap::with_capacity_and_hasher(commits.len(), Default::default());
    for (i, commit) in commits.iter().enumerate() {
        row_of.entry(commit.id.as_str()).or_insert(i);
    }
    let mut on_mainline = vec![false; commits.len()];
    for row in mainline_chain(commits, &row_of, hint) {
        on_mainline[row] = true;
    }
    head_chain(commits, &row_of, head_tip, |row| on_mainline[row])
        .into_iter()
        .map(|row| commits[row].id.clone())
        .collect()
}

/// Places every segment for a [`LanePolicy`] and returns the graph's width.
///
/// Pinned segments come first and take the first columns, in creation order
/// (the mainline, then HEAD). The others take the lowest column nothing holds
/// at any point of their life, best priority first, newest first within one.
fn place_by_priority(segments: &mut [Segment], window_end: usize) -> u32 {
    // Per column, the `alloc_from -> alloc_until` spans it holds: disjoint, so
    // only the last one starting at or above a segment's end can overlap it.
    let mut columns: Vec<BTreeMap<usize, usize>> = Vec::new();
    let mut loose: Vec<usize> = Vec::new();
    for (idx, seg) in segments.iter_mut().enumerate() {
        if seg.pinned {
            seg.column = columns.len() as u32;
            columns.push(BTreeMap::from([(
                seg.alloc_from,
                seg.alloc_until(window_end),
            )]));
        } else {
            loose.push(idx);
        }
    }
    loose.sort_unstable_by_key(|&idx| {
        let seg = &segments[idx];
        (seg.priority, Reverse(seg.newest), seg.alloc_from, idx)
    });
    for idx in loose {
        let start = segments[idx].alloc_from;
        let until = segments[idx].alloc_until(window_end);
        let free = columns.iter().position(|spans| {
            spans
                .range(..=until)
                .next_back()
                .is_none_or(|(_, &held_until)| held_until < start)
        });
        let column = free.unwrap_or_else(|| {
            columns.push(BTreeMap::new());
            columns.len() - 1
        });
        columns[column].insert(start, until);
        segments[idx].column = column as u32;
    }
    columns.len() as u32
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
            policy: LanePolicy::default(),
        }
    }

    /// Places branches by `policy`; see [`LanePolicy`].
    pub fn with_policy(mut self, policy: LanePolicy) -> Self {
        self.policy = policy;
        self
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
        self.solve_sparse_internal(commits.into_commit_vec(), hint, lane_hints)
            .0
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
        self.solve_sparse_internal(commits.into_commit_vec(), hint, lane_hints)
            .0
    }

    /// Like [`LaneSolver::solve_sparse_with_hints`], and also returns compact
    /// [`SolverFrontier`] metadata for subsequent incremental prefix re-solves.
    pub fn solve_sparse_with_hints_and_frontier(
        &mut self,
        commits: impl IntoCommitVec,
        hint: &MainlineHint,
        lane_hints: &HashMap<String, LaneHint>,
    ) -> (SolvedGraph, SolverFrontier) {
        self.solve_sparse_internal(commits.into_commit_vec(), hint, lane_hints)
    }

    /// Like [`LaneSolver::solve_sparse_with_hints_and_frontier`], reading prior
    /// `(lane, color_index)` hints directly from cached rows without allocating
    /// an owned `HashMap<String, LaneHint>`.
    pub fn solve_sparse_with_row_hints(
        &mut self,
        commits: impl IntoCommitVec,
        hint: &MainlineHint,
        prior_rows: &[impl LaneRowHint],
    ) -> (SolvedGraph, SolverFrontier) {
        let mut borrowed_hints: FxHashMap<&str, LaneHint> =
            FxHashMap::with_capacity_and_hasher(prior_rows.len(), Default::default());
        for row in prior_rows {
            borrowed_hints.insert(row.commit_id(), row.lane_hint());
        }
        self.solve_sparse_internal(commits.into_commit_vec(), hint, &borrowed_hints)
    }

    /// Like [`LaneSolver::solve_with_hints`], and also returns compact
    /// [`SolverFrontier`] metadata for subsequent incremental prefix re-solves.
    pub fn solve_with_hints_and_frontier(
        &mut self,
        commits: impl IntoCommitVec,
        hint: &MainlineHint,
        lane_hints: &HashMap<String, LaneHint>,
    ) -> (Vec<VisualCommitRow>, SolverFrontier) {
        let (solved, frontier) =
            self.solve_sparse_internal(commits.into_commit_vec(), hint, lane_hints);
        (solved.into_visual_rows(), frontier)
    }

    /// Like [`LaneSolver::solve_with_hints_and_frontier`], reading prior
    /// `(lane, color_index)` hints directly from a slice of cached rows
    /// (`VisualCommitRow` or `SolvedCommitRow`) without allocating an owned
    /// `HashMap<String, LaneHint>`.
    pub fn solve_with_row_hints(
        &mut self,
        commits: impl IntoCommitVec,
        hint: &MainlineHint,
        prior_rows: &[impl LaneRowHint],
    ) -> (Vec<VisualCommitRow>, SolverFrontier) {
        let (solved, frontier) = self.solve_sparse_with_row_hints(commits, hint, prior_rows);
        (solved.into_visual_rows(), frontier)
    }

    fn solve_sparse_internal(
        &mut self,
        commits: Vec<RawCommitNode>,
        hint: &MainlineHint,
        lane_hints: &impl LaneHintLookup,
    ) -> (SolvedGraph, SolverFrontier) {
        let n = commits.len();
        if n == 0 {
            return (
                SolvedGraph::default(),
                SolverFrontier {
                    palette_size: self.palette_size,
                    max_lane: 0,
                },
            );
        }
        let window_end = n - 1;
        const NONE_SEG: usize = usize::MAX;
        let policy = (!self.policy.is_empty()).then_some(&self.policy);
        let use_prior_lanes = policy.is_none() && !lane_hints.is_empty();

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
            if let Some(policy) = policy {
                // HEAD's own commits are claimed the same way, second, so the
                // mainline keeps every commit the two share.
                let chain = head_chain(&commits, &row_of, policy.head_tip.as_deref(), |row| {
                    pending[row] != NONE_SEG
                });
                if let Some(&tip) = chain.first() {
                    let mut head =
                        Segment::new(0, tip, tip).with_color_seed(commits[tip].id.as_str());
                    head.pinned = true;
                    segments.push(head);
                    let head_segment = segments.len() - 1;
                    for &row in &chain {
                        pending[row] = head_segment;
                        pending_count += 1;
                    }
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
                    segments.push(Segment::new(i, i, i).with_color_seed(commit.id.as_str()));
                    segments.len() - 1
                };
                seg_of_row[i] = seg_id;
                segments[seg_id].last_row = i;
                if let Some(policy) = policy {
                    let seg = &mut segments[seg_id];
                    seg.newest = seg.newest.max(commit.timestamp);
                    if let Some(&priority) = policy.tip_priorities.get(commit.id.as_str()) {
                        seg.priority = seg.priority.min(priority);
                    }
                }
                if seg_id != MAINLINE_SEGMENT && segments[seg_id].hint.is_none() && use_prior_lanes
                {
                    if let Some(prior) = lane_hints.get_hint(commit.id.as_str()) {
                        segments[seg_id].hint = Some(prior);
                    }
                }

                // Does this segment's chain continue below this commit? Set by a
                // live first parent (continuation or close); when the first
                // parent is dead (empty / ghost / malformed), the first unowned
                // merged-in parent inherits the column instead, so a merge whose
                // mainline left the window still draws compactly straight down.
                // A pinned segment (the mainline, a pinned HEAD) never inherits: its
                // rail means "this branch's own first-parent history", so it ends
                // with a stub instead.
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
                    } else if !continues_below && !segments[seg_id].pinned {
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
                        let mut spawned_seg = Segment::new(i, i + 1, parent_row)
                            .with_color_seed(commits[parent_row].id.as_str());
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
        //
        // A `LanePolicy` places by priority instead: see `place_by_priority`.
        let mut width: u32 = 1;
        if policy.is_some() {
            width = place_by_priority(&mut segments, window_end);
        } else {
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
                    |s| segments[s].alloc_until(window_end),
                    |s| segments[s].last_row,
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
            refine_deferred_close_segments(
                &deferred_close,
                width,
                &mut placed_cols,
                &mut segments,
                |_s, seg| seg.alloc_until(window_end),
                |_s, seg| seg.last_row,
            );
        }
        debug_assert_eq!(segments[MAINLINE_SEGMENT].column, MAINLINE_COLUMN);

        // Colors rotate through the palette, never handing a live neighbour's
        // color to a new segment while a free one remains: two same-colored
        // lanes crossing is exactly the case a reader cannot untangle. A
        // recycled column's next occupant additionally avoids its previous
        // occupant's color while the two are visually adjacent — same
        // column, same color, a row or two apart reads as ONE continuous
        // branch, which is a lie. When more segments overlap than the
        // palette has entries, a deterministic segment-local non-mainline
        // color hash is used instead of the global cursor so saturated
        // histories stay shift-invariant for incremental prefix convergence.
        // The mainline is swept first with the cursor at MAINLINE_COLOR, so
        // it always paints in that slot and holds it for the whole window.
        {
            /// Rows between a column's previous occupant ending and its next
            /// beginning under which the two still read as one line.
            const ADJACENT_REUSE_ROWS: usize = 2;
            let palette = self.palette_size as usize;
            let mainline_color = MAINLINE_COLOR % self.palette_size;
            let mut hinted_color_intervals: Vec<Vec<(usize, usize)>> = vec![Vec::new(); palette];
            let mut color_reserved = vec![false; segments.len()];
            if use_prior_lanes {
                for (s, seg) in segments.iter_mut().enumerate().skip(1) {
                    let Some(prior) = seg.hint else {
                        continue;
                    };
                    if (prior.color as usize) >= palette || prior.color == mainline_color {
                        continue;
                    }
                    let start = seg.alloc_from;
                    let until = seg.alloc_until(window_end);
                    insert_merged_interval(
                        &mut hinted_color_intervals[prior.color as usize],
                        start,
                        until,
                    );
                    seg.color = prior.color;
                    color_reserved[s] = true;
                }
            }
            let mut in_use = vec![0u32; palette];
            let mut expiry: BinaryHeap<Reverse<(usize, u32)>> = BinaryHeap::new();
            let mut cursor: usize = MAINLINE_COLOR as usize;
            // Per column: (alloc_until, color) of its latest occupant so far.
            // Allocation order is start order, so this IS the predecessor. A
            // policy hands out columns in another order, so there the segments
            // are taken by start, inner column first.
            let mut column_history: Vec<Option<(usize, u32)>> = vec![None; width as usize];
            let mut sweep: Vec<usize> = (0..segments.len()).collect();
            if policy.is_some() {
                sweep.sort_by_key(|&s| (segments[s].alloc_from, segments[s].column));
            }
            for s in sweep {
                let start = segments[s].alloc_from;
                let until = segments[s].alloc_until(window_end);
                while let Some(&Reverse((exp_until, color))) = expiry.peek() {
                    if exp_until < start {
                        expiry.pop();
                        in_use[color as usize] = in_use[color as usize].saturating_sub(1);
                    } else {
                        break;
                    }
                }
                let seg_column = segments[s].column;
                let avoid = column_history[seg_column as usize].and_then(|(prev_until, color)| {
                    (start <= prev_until.saturating_add(ADJACENT_REUSE_ROWS)).then_some(color)
                });
                let spawn_parent_color = segments[s].spawn_from.map(|p| segments[p].color);
                let chosen = if color_reserved[s] {
                    segments[s].color
                } else {
                    let color_free_of_hints = |cand: usize| -> bool {
                        !intervals_overlap(&hinted_color_intervals[cand], start, until)
                    };
                    let mut chosen = mainline_color;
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
                                found = true;
                                break;
                            }
                        }
                    }
                    if !found {
                        // Every palette slot is concurrently live: pick a
                        // deterministic segment-local non-mainline color so
                        // saturated histories never depend on global cursor
                        // history or steal MAINLINE_COLOR.
                        chosen = saturated_non_mainline_color(
                            segments[s].color_seed,
                            seg_column,
                            palette,
                            mainline_color,
                            avoid,
                            spawn_parent_color,
                        );
                    }
                    chosen
                };
                segments[s].color = chosen;
                cursor = (chosen as usize + 1) % palette;
                in_use[chosen as usize] += 1;
                expiry.push(Reverse((until, chosen)));
                column_history[seg_column as usize] = Some((until, chosen));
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

        let frontier = SolverFrontier {
            palette_size: self.palette_size,
            max_lane: width.saturating_sub(1),
        };
        (
            SolvedGraph {
                rows: solved_rows,
                segments: lane_segments,
                width,
            },
            frontier,
        )
    }

    /// Incrementally solves `prefix` prepended onto `cached_rows` by re-solving
    /// only `prefix` plus the minimal convergence zone `cached_rows[0..c]` until
    /// active lanes and boundary reservations match `cached_rows` verbatim.
    ///
    /// Returns `None` whenever the mainline anchor changed, a parent attaches
    /// deeper than [`MAX_PREFIX_CONVERGENCE_ROWS`], or active lanes fail to
    /// converge within the bounded row budget; callers should then fall back to
    /// [`LaneSolver::solve_with_row_hints`].
    pub fn solve_incremental_prefix(
        &mut self,
        prefix: &[RawCommitNode],
        cached_rows: &[VisualCommitRow],
        max_commits: usize,
        hint: &MainlineHint,
        old_mainline_id: Option<&str>,
        frontier: Option<&SolverFrontier>,
    ) -> Option<PrefixSolveResult> {
        self.solve_incremental_prefix_source(
            prefix,
            &DenseCachedRows(cached_rows),
            0,
            None,
            max_commits,
            hint,
            old_mainline_id,
            frontier,
        )
    }

    /// Sparse counterpart to [`LaneSolver::solve_incremental_prefix`] operating
    /// directly on [`SolvedCommitRow`]s and sorted [`LaneSegment`] intervals
    /// without materializing dense per-row `active_lanes` vectors.
    #[allow(clippy::too_many_arguments)]
    pub fn solve_incremental_prefix_sparse(
        &mut self,
        prefix: &[RawCommitNode],
        cached_rows: &[SolvedCommitRow],
        cached_segments: &[LaneSegment],
        cached_max_end_prefix: &[u32],
        max_commits: usize,
        hint: &MainlineHint,
        old_mainline_id: Option<&str>,
        frontier: Option<&SolverFrontier>,
    ) -> Option<PrefixSolveResult> {
        self.solve_incremental_prefix_source(
            prefix,
            &SparseCachedRows {
                rows: cached_rows,
                segments: cached_segments,
                max_end_prefix: cached_max_end_prefix,
            },
            0,
            None,
            max_commits,
            hint,
            old_mainline_id,
            frontier,
        )
    }

    /// Session-backed counterpart to [`LaneSolver::solve_incremental_prefix`]
    /// operating directly on a chunked [`crate::graph::SolvedGraphSession`]
    /// without materializing flat row or segment vectors.
    #[allow(clippy::too_many_arguments)]
    pub fn solve_incremental_prefix_session(
        &mut self,
        prefix: &[RawCommitNode],
        session: &crate::graph::SolvedGraphSession,
        max_commits: usize,
        hint: &MainlineHint,
        old_mainline_id: Option<&str>,
        frontier: Option<&SolverFrontier>,
    ) -> Option<PrefixSolveResult> {
        self.solve_incremental_prefix_source(
            prefix,
            session,
            0,
            None,
            max_commits,
            hint,
            old_mainline_id,
            frontier,
        )
    }

    /// Replaces `session[0..replace_old_prefix]` with `prefix` and converges
    /// into `session[replace_old_prefix..kept_suffix_end]`, used by bounded
    /// boundary re-condensation on coarsened and linear-collapsed sessions.
    #[allow(clippy::too_many_arguments)]
    pub fn solve_incremental_prefix_replacing_session(
        &mut self,
        prefix: &[RawCommitNode],
        session: &crate::graph::SolvedGraphSession,
        replace_old_prefix: usize,
        kept_suffix_end: usize,
        hint: &MainlineHint,
        old_mainline_id: Option<&str>,
        frontier: Option<&SolverFrontier>,
    ) -> Option<PrefixSolveResult> {
        self.solve_incremental_prefix_source(
            prefix,
            session,
            replace_old_prefix,
            Some(kept_suffix_end),
            usize::MAX,
            hint,
            old_mainline_id,
            frontier,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn solve_incremental_prefix_source<C: CachedPrefixSource>(
        &mut self,
        prefix: &[RawCommitNode],
        cached: &C,
        replace_old_prefix: usize,
        explicit_kept_suffix_end: Option<usize>,
        max_commits: usize,
        hint: &MainlineHint,
        old_mainline_id: Option<&str>,
        frontier: Option<&SolverFrontier>,
    ) -> Option<PrefixSolveResult> {
        // A policy places by priority over the whole window; a prefix alone
        // cannot tell where its branches go.
        if !self.policy.is_empty() {
            return None;
        }
        let k = prefix.len();
        let m = cached.len();
        if k == 0 || m == 0 || max_commits == 0 {
            return None;
        }
        if let Some(f) = frontier {
            if f.palette_size != self.palette_size {
                return None;
            }
        }
        let m_kept = match explicit_kept_suffix_end {
            Some(end) => {
                if end > m || replace_old_prefix >= end {
                    return None;
                }
                end
            }
            None => {
                if k >= max_commits {
                    return None;
                }
                m.min(max_commits - k)
            }
        };
        if m_kept == 0 || replace_old_prefix >= m_kept {
            return None;
        }
        let scan_limit = m_kept.min(replace_old_prefix.saturating_add(MAX_PREFIX_CONVERGENCE_ROWS));

        let mut prefix_row_of: FxHashMap<&str, usize> =
            FxHashMap::with_capacity_and_hasher(k, Default::default());
        for (idx, commit) in prefix.iter().enumerate() {
            if commit.id.is_empty() || prefix_row_of.insert(commit.id.as_str(), idx).is_some() {
                return None;
            }
        }

        // Preserve prior-row hints for surviving rows inside the replaced prefix
        // (`0..replace_old_prefix`) so condensed boundary re-solves match full
        // `solve_sparse_with_row_hints` bit-for-bit.
        let mut old_prefix_hints: FxHashMap<&str, LaneHint> =
            FxHashMap::with_capacity_and_hasher(replace_old_prefix, Default::default());
        for idx in 0..replace_old_prefix {
            let old_row = cached.row(idx);
            if !old_row.id.is_empty() {
                old_prefix_hints.entry(old_row.id).or_insert(LaneHint {
                    column: old_row.lane,
                    color: old_row.color_index,
                });
            }
        }

        let mut cached_prefix_map: FxHashMap<&str, usize> = FxHashMap::with_capacity_and_hasher(
            scan_limit - replace_old_prefix,
            Default::default(),
        );
        for idx in replace_old_prefix..scan_limit {
            let id = cached.row(idx).id;
            if !id.is_empty() {
                cached_prefix_map.entry(id).or_insert(idx);
            }
        }

        // Verify no duplicate IDs between prefix and cached suffix, and find the
        // deepest row in `cached[replace_old_prefix..]` referenced by any parent of `prefix`.
        let mut max_attach_old_row: Option<usize> = None;
        for (i, commit) in prefix.iter().enumerate() {
            if cached_prefix_map.contains_key(commit.id.as_str()) {
                return None;
            }
            for parent in &commit.parent_ids {
                if parent.is_empty() {
                    continue;
                }
                if let Some(&pr) = prefix_row_of.get(parent.as_str()) {
                    if pr <= i {
                        return None;
                    }
                    continue;
                }
                if let Some(&old_r) = cached_prefix_map.get(parent.as_str()) {
                    max_attach_old_row =
                        Some(max_attach_old_row.map_or(old_r, |cur| cur.max(old_r)));
                } else if scan_limit < m_kept {
                    // Parent might sit deeper than `scan_limit` in `cached`;
                    // fall back to full solve rather than risking a false dangling stub.
                    return None;
                }
            }
        }

        // Verify mainline continuity: the new mainline must reach the topmost
        // `is_mainline` anchor in `cached[replace_old_prefix..scan_limit]`.
        let old_ml_row = if replace_old_prefix == 0 {
            let old_mainline_id = old_mainline_id?;
            let r = *cached_prefix_map.get(old_mainline_id)?;
            if !cached.row(r).is_mainline {
                return None;
            }
            r
        } else {
            (replace_old_prefix..scan_limit).find(|&idx| cached.row(idx).is_mainline)?
        };
        let lookup_combined = |id: &str| -> Option<usize> {
            if id.is_empty() {
                return None;
            }
            if let Some(&r) = prefix_row_of.get(id) {
                return Some(r);
            }
            cached_prefix_map
                .get(id)
                .map(|&r| k + (r - replace_old_prefix))
        };
        let first_parent_combined = |row: usize| -> Option<usize> {
            let parent = if row < k {
                prefix[row].parent_ids.first()?
            } else {
                cached
                    .row(replace_old_prefix + (row - k))
                    .parent_ids
                    .first()?
            };
            lookup_combined(parent).filter(|&r| r > row)
        };
        let chain_reaches = |start: usize, target: usize| -> bool {
            let mut cur = start;
            while cur < target {
                match first_parent_combined(cur) {
                    Some(next) => cur = next,
                    None => return false,
                }
            }
            cur == target
        };

        let anchor = hint
            .branch_tips
            .iter()
            .find_map(|id| lookup_combined(id))
            .or_else(|| hint.fallback_tip.as_deref().and_then(lookup_combined))
            .unwrap_or(0);
        let mut ml_tip = anchor;
        let mut extended = true;
        while extended {
            extended = false;
            for id in &hint.branch_tips {
                let Some(row) = lookup_combined(id) else {
                    continue;
                };
                if row < ml_tip && chain_reaches(row, ml_tip) {
                    ml_tip = row;
                    extended = true;
                }
            }
        }
        let old_ml_combined = k + (old_ml_row - replace_old_prefix);
        if ml_tip > old_ml_combined || !chain_reaches(ml_tip, old_ml_combined) {
            return None;
        }

        // Start convergence search right after the deepest attachment (and at
        // least past `old_ml_row` if mainline advanced through `prefix`).
        let mut c = match max_attach_old_row {
            Some(r) => (r + 1).min(scan_limit),
            None => (replace_old_prefix + 1).min(scan_limit),
        };
        if ml_tip < old_ml_combined {
            c = c.max((old_ml_row + 1).min(scan_limit));
        }

        for _attempt in 0..4 {
            match self.try_solve_prefix_at(
                prefix,
                cached,
                replace_old_prefix,
                c,
                m_kept,
                ml_tip,
                frontier,
                &prefix_row_of,
                &old_prefix_hints,
                &cached_prefix_map,
            ) {
                PrefixAttempt::Converged(result) => return Some(result),
                PrefixAttempt::RetryAt(next_c) if next_c > c && next_c <= scan_limit => {
                    c = next_c;
                }
                PrefixAttempt::Fallback | PrefixAttempt::RetryAt(_) => return None,
            }
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn try_solve_prefix_at<C: CachedPrefixSource>(
        &mut self,
        prefix: &[RawCommitNode],
        cached: &C,
        replace_old_prefix: usize,
        c: usize,
        m_kept: usize,
        ml_tip: usize,
        frontier: Option<&SolverFrontier>,
        prefix_row_of: &FxHashMap<&str, usize>,
        old_prefix_hints: &FxHashMap<&str, LaneHint>,
        cached_prefix_map: &FxHashMap<&str, usize>,
    ) -> PrefixAttempt {
        const NONE_SEG: usize = usize::MAX;
        let k = prefix.len();
        let kept_in_local = c.saturating_sub(replace_old_prefix);
        let local_n = k + kept_in_local;
        let window_end = local_n - 1;

        enum LocalConnSpec {
            Dangling,
            Edge {
                segment: usize,
                target_row: usize,
            },
            BoundaryFixed {
                target_lane: u32,
                target_color: u32,
                target_row: usize,
            },
        }

        struct BoundaryExpectation {
            lane: u32,
            color: u32,
            is_mainline: bool,
            visual_active_at_end: bool,
        }

        let mut segments: Vec<Segment> = Vec::new();
        let mut seg_boundary: Vec<Option<BoundaryExpectation>> = Vec::new();
        let mut seg_of_row: Vec<usize> = vec![0; local_n];
        let mut conn_specs_flat: Vec<LocalConnSpec> = Vec::with_capacity(local_n);
        let mut conn_offsets: Vec<usize> = Vec::with_capacity(local_n + 1);
        conn_offsets.push(0);

        let lookup_local = |id: &str| -> Option<usize> {
            if id.is_empty() {
                return None;
            }
            if let Some(&r) = prefix_row_of.get(id) {
                return Some(r);
            }
            cached_prefix_map
                .get(id)
                .copied()
                .filter(|&r| r >= replace_old_prefix && r < c)
                .map(|r| k + (r - replace_old_prefix))
        };

        // ---- Pass 0: reserve mainline within `0..local_n`.
        let mut pending: Vec<usize> = vec![NONE_SEG; local_n];
        let mut pending_count: usize = 0;
        let mut mainline_crosses = false;
        {
            let mut mainline = Segment::new(0, ml_tip.min(local_n), ml_tip.min(window_end));
            mainline.pinned = true;
            segments.push(mainline);
            seg_boundary.push(None);
            let mut cur = ml_tip;
            while cur < local_n {
                if pending[cur] == NONE_SEG {
                    pending_count += 1;
                }
                pending[cur] = MAINLINE_SEGMENT;
                let parent_opt = if cur < k {
                    prefix[cur].parent_ids.first()
                } else {
                    cached
                        .row(replace_old_prefix + (cur - k))
                        .parent_ids
                        .first()
                };
                let Some(parent_id) = parent_opt else {
                    break;
                };
                if let Some(next_row) = lookup_local(parent_id).filter(|&r| r > cur) {
                    cur = next_row;
                } else {
                    // Check if mainline continues across `c` into `cached[c..m_kept]`.
                    if cur >= k {
                        let old_j = replace_old_prefix + (cur - k);
                        if let Some(conn) = cached.row(old_j).connections.first() {
                            if !conn.is_dangling {
                                let old_target = old_j + conn.to_row_offset as usize;
                                if old_target >= c
                                    && old_target < m_kept
                                    && cached.row(old_target).is_mainline
                                {
                                    mainline_crosses = true;
                                }
                            }
                        }
                    }
                    break;
                }
            }
            if mainline_crosses {
                seg_boundary[MAINLINE_SEGMENT] = Some(BoundaryExpectation {
                    lane: MAINLINE_COLUMN,
                    color: MAINLINE_COLOR % self.palette_size,
                    is_mainline: true,
                    visual_active_at_end: true,
                });
            }
        }

        // Boundary targets in `cached_rows[c..m_kept]` that were spawned by a
        // merge row in `cached_rows[replace_old_prefix..c]`.
        let mut boundary_pending: FxHashMap<usize, usize> = FxHashMap::default();
        // For segments in `0..local_n` whose closing connector crosses `c`,
        // remember their expected `(lane, color)` from `cached_rows`.
        let mut crossing_close_expectation: Vec<Option<(u32, u32)>> = vec![None; 1];

        // ---- Pass 1: build segments and flat connection specs for `0..local_n`.
        for i in 0..local_n {
            let seg_id = if pending[i] != NONE_SEG {
                let seg = pending[i];
                pending[i] = NONE_SEG;
                pending_count -= 1;
                seg
            } else {
                let tip_id = if i < k {
                    prefix[i].id.as_str()
                } else {
                    cached.row(replace_old_prefix + (i - k)).id
                };
                segments.push(Segment::new(i, i, i).with_color_seed(tip_id));
                seg_boundary.push(None);
                crossing_close_expectation.push(None);
                segments.len() - 1
            };
            seg_of_row[i] = seg_id;
            segments[seg_id].last_row = i;

            if i < k {
                if seg_id != MAINLINE_SEGMENT && segments[seg_id].hint.is_none() {
                    if let Some(&hint) = old_prefix_hints.get(prefix[i].id.as_str()) {
                        segments[seg_id].hint = Some(hint);
                    }
                }
            } else {
                let old_row = cached.row(replace_old_prefix + (i - k));
                if seg_id != MAINLINE_SEGMENT && segments[seg_id].hint.is_none() {
                    segments[seg_id].hint = Some(LaneHint {
                        column: old_row.lane,
                        color: old_row.color_index,
                    });
                }
            }

            let parent_ids: &[String] = if i < k {
                &prefix[i].parent_ids
            } else {
                cached.row(replace_old_prefix + (i - k)).parent_ids
            };
            let mut continues_below = false;

            for (k_idx, parent_id) in parent_ids.iter().enumerate() {
                if let Some(parent_row) = lookup_local(parent_id).filter(|&r| r > i) {
                    if k_idx == 0 {
                        let existing = pending[parent_row];
                        if existing != NONE_SEG && existing != seg_id {
                            conn_specs_flat.push(LocalConnSpec::Edge {
                                segment: existing,
                                target_row: parent_row,
                            });
                            let seg = &mut segments[seg_id];
                            seg.close_target = Some(
                                seg.close_target
                                    .map_or(parent_row, |cur| cur.max(parent_row)),
                            );
                            if seg.close_into.is_none() {
                                seg.close_into = Some(existing);
                            }
                        } else if existing == seg_id {
                            conn_specs_flat.push(LocalConnSpec::Edge {
                                segment: seg_id,
                                target_row: parent_row,
                            });
                        } else {
                            pending[parent_row] = seg_id;
                            pending_count += 1;
                            conn_specs_flat.push(LocalConnSpec::Edge {
                                segment: seg_id,
                                target_row: parent_row,
                            });
                        }
                        continues_below = true;
                    } else if pending[parent_row] != NONE_SEG {
                        conn_specs_flat.push(LocalConnSpec::Edge {
                            segment: pending[parent_row],
                            target_row: parent_row,
                        });
                    } else if !continues_below && seg_id != MAINLINE_SEGMENT {
                        pending[parent_row] = seg_id;
                        pending_count += 1;
                        conn_specs_flat.push(LocalConnSpec::Edge {
                            segment: seg_id,
                            target_row: parent_row,
                        });
                        continues_below = true;
                    } else {
                        let parent_commit_id = if parent_row < k {
                            prefix[parent_row].id.as_str()
                        } else {
                            cached.row(replace_old_prefix + (parent_row - k)).id
                        };
                        let mut spawned_seg =
                            Segment::new(i, i + 1, parent_row).with_color_seed(parent_commit_id);
                        spawned_seg.spawn_from = Some(seg_id);
                        segments.push(spawned_seg);
                        seg_boundary.push(None);
                        crossing_close_expectation.push(None);
                        let spawned = segments.len() - 1;
                        pending[parent_row] = spawned;
                        pending_count += 1;
                        conn_specs_flat.push(LocalConnSpec::Edge {
                            segment: spawned,
                            target_row: parent_row,
                        });
                    }
                    continue;
                }

                // Not in `0..local_n`: if `i < k`, it's out-of-window (dangling).
                if i < k {
                    conn_specs_flat.push(LocalConnSpec::Dangling);
                    continue;
                }

                // For `i >= k`, inspect the cached row's connection to check
                // whether this edge crosses `c` into `cached_rows[c..m_kept]`.
                let old_j = replace_old_prefix + (i - k);
                let old_row = cached.row(old_j);
                let Some(old_conn) = old_row.connections.get(k_idx) else {
                    conn_specs_flat.push(LocalConnSpec::Dangling);
                    continue;
                };
                if old_conn.is_dangling {
                    conn_specs_flat.push(LocalConnSpec::Dangling);
                    continue;
                }
                let old_target = old_j + old_conn.to_row_offset as usize;
                if old_target >= m_kept || old_target < c {
                    conn_specs_flat.push(LocalConnSpec::Dangling);
                    continue;
                }

                let target_row = k + (old_target - replace_old_prefix);
                let target_visual = cached.row(old_target);
                let target_lane = target_visual.lane;
                let target_color = target_visual.color_index;
                let target_is_mainline = target_visual.is_mainline;

                if k_idx == 0 {
                    if old_row.lane == target_lane && old_row.is_mainline == target_is_mainline {
                        // Direct continuation of `seg_id` across boundary `c`.
                        seg_boundary[seg_id] = Some(BoundaryExpectation {
                            lane: target_lane,
                            color: target_color,
                            is_mainline: target_is_mainline,
                            visual_active_at_end: true,
                        });
                        conn_specs_flat.push(LocalConnSpec::Edge {
                            segment: seg_id,
                            target_row,
                        });
                    } else {
                        // Closing connector from `seg_id` into `old_target` across `c`.
                        segments[seg_id].close_target = Some(
                            segments[seg_id]
                                .close_target
                                .map_or(target_row, |cur| cur.max(target_row)),
                        );
                        crossing_close_expectation[seg_id] =
                            Some((old_row.lane, old_row.color_index));
                        conn_specs_flat.push(LocalConnSpec::BoundaryFixed {
                            target_lane,
                            target_color,
                            target_row,
                        });
                    }
                    continues_below = true;
                } else if let Some(&existing_spawned) = boundary_pending.get(&old_target) {
                    conn_specs_flat.push(LocalConnSpec::Edge {
                        segment: existing_spawned,
                        target_row,
                    });
                } else if !continues_below
                    && seg_id != MAINLINE_SEGMENT
                    && old_row.lane == target_lane
                    && !target_is_mainline
                {
                    seg_boundary[seg_id] = Some(BoundaryExpectation {
                        lane: target_lane,
                        color: target_color,
                        is_mainline: false,
                        visual_active_at_end: true,
                    });
                    conn_specs_flat.push(LocalConnSpec::Edge {
                        segment: seg_id,
                        target_row,
                    });
                    continues_below = true;
                } else if !target_is_mainline && !cached.is_lane_active_at(old_j, target_lane) {
                    // Merge row `i` spawned a new branch segment whose first
                    // commit is `old_target >= c`.
                    let mut spawned_seg =
                        Segment::new(i, i + 1, local_n).with_color_seed(target_visual.id);
                    spawned_seg.spawn_from = Some(seg_id);
                    spawned_seg.hint = Some(LaneHint {
                        column: target_lane,
                        color: target_color,
                    });
                    segments.push(spawned_seg);
                    seg_boundary.push(Some(BoundaryExpectation {
                        lane: target_lane,
                        color: target_color,
                        is_mainline: false,
                        visual_active_at_end: true,
                    }));
                    crossing_close_expectation.push(None);
                    let spawned = segments.len() - 1;
                    boundary_pending.insert(old_target, spawned);
                    conn_specs_flat.push(LocalConnSpec::Edge {
                        segment: spawned,
                        target_row,
                    });
                } else {
                    conn_specs_flat.push(LocalConnSpec::BoundaryFixed {
                        target_lane,
                        target_color,
                        target_row,
                    });
                }
            }
            conn_offsets.push(conn_specs_flat.len());
        }
        if pending_count != 0 {
            return PrefixAttempt::Fallback;
        }

        // Stub padding for dangling edges on a segment's last commit.
        for i in 0..local_n {
            let specs = &conn_specs_flat[conn_offsets[i]..conn_offsets[i + 1]];
            if specs.iter().any(|s| matches!(s, LocalConnSpec::Dangling)) {
                let seg_id = seg_of_row[i];
                if seg_boundary[seg_id].is_none() && segments[seg_id].last_row == i {
                    segments[seg_id].dangling_tail = true;
                }
            }
        }

        let effective_until = |s: usize, seg: &Segment| -> usize {
            if seg_boundary[s].is_some() {
                local_n
            } else {
                seg.alloc_until(window_end)
            }
        };
        let effective_visual_end = |s: usize, seg: &Segment| -> usize {
            if seg_boundary[s]
                .as_ref()
                .is_some_and(|b| b.visual_active_at_end)
            {
                window_end
            } else {
                seg.last_row
            }
        };

        // ---- Pass 2: interval column allocation + colors on `0..local_n`.
        let mut width: u32 = 1;
        #[cfg(test)]
        let placed_cols_check: Vec<Vec<usize>>;
        {
            let seg_count = segments.len();
            let mut allocated = vec![false; seg_count];
            segments[MAINLINE_SEGMENT].column = MAINLINE_COLUMN;
            allocated[MAINLINE_SEGMENT] = true;

            let mut hinted_intervals: HashMap<u32, Vec<(usize, usize)>> = HashMap::new();
            let mut placed_cols: Vec<Vec<usize>> = vec![Vec::new()];
            placed_cols[MAINLINE_COLUMN as usize].push(MAINLINE_SEGMENT);
            for s in 1..seg_count {
                let Some(prior) = segments[s].hint else {
                    continue;
                };
                if prior.column == MAINLINE_COLUMN
                    || (prior.column as usize) > seg_count.saturating_add(64)
                {
                    continue;
                }
                let start = segments[s].alloc_from;
                let until = effective_until(s, &segments[s]);
                let intervals = hinted_intervals.entry(prior.column).or_default();
                let overlaps = intervals
                    .last()
                    .is_some_and(|&(_, prev_until)| prev_until >= start);
                if !overlaps {
                    intervals.push((start, until));
                    segments[s].column = prior.column;
                    allocated[s] = true;
                    width = width.max(prior.column.saturating_add(1));
                    if placed_cols.len() < width as usize {
                        placed_cols.resize_with(width as usize, Vec::new);
                    }
                    placed_cols[prior.column as usize].push(s);
                }
            }

            let mut free: BTreeSet<u32> = BTreeSet::new();
            let mut busy: BinaryHeap<Reverse<(usize, u32)>> = BinaryHeap::new();
            busy.push(Reverse((
                effective_until(MAINLINE_SEGMENT, &segments[MAINLINE_SEGMENT]),
                MAINLINE_COLUMN,
            )));
            if !hinted_intervals.is_empty() {
                for col in 1..width {
                    free.insert(col);
                }
            }

            let mut deferred_close: Vec<usize> = Vec::new();

            for s in 1..seg_count {
                let start = segments[s].alloc_from;
                let until = effective_until(s, &segments[s]);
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
                    |s| effective_until(s, &segments[s]),
                    |s| effective_visual_end(s, &segments[s]),
                    &hinted_intervals,
                    anchors,
                    start,
                    until,
                );
                let column = match column {
                    Some(col) => {
                        free.remove(&col);
                        col
                    }
                    None => {
                        let col = width;
                        width += 1;
                        placed_cols.push(Vec::new());
                        col
                    }
                };
                segments[s].column = column;
                allocated[s] = true;
                insert_placed_segment(&mut placed_cols[column as usize], s, &segments);
                busy.push(Reverse((until, column)));
            }

            refine_deferred_close_segments(
                &deferred_close,
                width,
                &mut placed_cols,
                &mut segments,
                effective_until,
                effective_visual_end,
            );
            #[cfg(test)]
            {
                placed_cols_check = placed_cols;
            }
        }

        {
            const ADJACENT_REUSE_ROWS: usize = 2;
            let palette = self.palette_size as usize;
            let mainline_color = MAINLINE_COLOR % self.palette_size;
            let mut hinted_color_intervals: Vec<Vec<(usize, usize)>> = vec![Vec::new(); palette];
            let mut color_reserved = vec![false; segments.len()];
            for s in 1..segments.len() {
                let Some(prior) = segments[s].hint else {
                    continue;
                };
                if (prior.color as usize) >= palette || prior.color == mainline_color {
                    continue;
                }
                let start = segments[s].alloc_from;
                let until = effective_until(s, &segments[s]);
                insert_merged_interval(
                    &mut hinted_color_intervals[prior.color as usize],
                    start,
                    until,
                );
                segments[s].color = prior.color;
                color_reserved[s] = true;
            }
            let mut in_use = vec![0u32; palette];
            let mut expiry: BinaryHeap<Reverse<(usize, u32)>> = BinaryHeap::new();
            let mut cursor: usize = MAINLINE_COLOR as usize;
            let mut column_history: Vec<Option<(usize, u32)>> = vec![None; width as usize];
            for s in 0..segments.len() {
                let start = segments[s].alloc_from;
                let until = effective_until(s, &segments[s]);
                while let Some(&Reverse((exp_until, color))) = expiry.peek() {
                    if exp_until < start {
                        expiry.pop();
                        in_use[color as usize] = in_use[color as usize].saturating_sub(1);
                    } else {
                        break;
                    }
                }
                let avoid =
                    column_history[segments[s].column as usize].and_then(|(prev_until, color)| {
                        (start <= prev_until.saturating_add(ADJACENT_REUSE_ROWS)).then_some(color)
                    });
                let chosen = if color_reserved[s] {
                    segments[s].color
                } else {
                    let color_free_of_hints = |cand: usize| -> bool {
                        !intervals_overlap(&hinted_color_intervals[cand], start, until)
                    };
                    let mut chosen = mainline_color;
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
                        for step in 0..palette {
                            let candidate = (cursor + step) % palette;
                            if in_use[candidate] == 0 {
                                chosen = candidate as u32;
                                found = true;
                                break;
                            }
                        }
                    }
                    if !found {
                        let spawn_parent_color = segments[s].spawn_from.map(|p| segments[p].color);
                        chosen = saturated_non_mainline_color(
                            segments[s].color_seed,
                            segments[s].column,
                            palette,
                            mainline_color,
                            avoid,
                            spawn_parent_color,
                        );
                    }
                    chosen
                };
                segments[s].color = chosen;
                cursor = (chosen as usize + 1) % palette;
                in_use[chosen as usize] += 1;
                expiry.push(Reverse((until, chosen)));
                column_history[segments[s].column as usize] = Some((until, chosen));
            }
        }

        // ---- Convergence check at `local_n` (row `c` in `cached_rows`).
        let mut max_leak_old_row: Option<usize> = None;
        for (s, seg) in segments.iter().enumerate() {
            if let Some(expected) = &seg_boundary[s] {
                if seg.column != expected.lane
                    || seg.color != expected.color
                    || (s == MAINLINE_SEGMENT) != expected.is_mainline
                {
                    return PrefixAttempt::Fallback;
                }
            } else if let Some((exp_lane, exp_color)) = crossing_close_expectation[s] {
                if seg.column != exp_lane || seg.color != exp_color {
                    return PrefixAttempt::Fallback;
                }
            } else if s != MAINLINE_SEGMENT {
                let until = seg.alloc_until(window_end);
                if until >= local_n {
                    let leak_old = replace_old_prefix + (until - k);
                    max_leak_old_row =
                        Some(max_leak_old_row.map_or(leak_old, |cur| cur.max(leak_old)));
                }
            }
        }
        if let Some(leak_old) = max_leak_old_row {
            return PrefixAttempt::RetryAt(leak_old + 1);
        }

        // ---- Pass 3: emit visual rows for `0..local_n`.
        let mut start_head: Vec<usize> = vec![NONE_SEG; local_n + 1];
        let mut start_next: Vec<usize> = vec![NONE_SEG; segments.len()];
        let mut end_head: Vec<usize> = vec![NONE_SEG; local_n + 1];
        let mut end_next: Vec<usize> = vec![NONE_SEG; segments.len()];
        for (s, seg) in segments.iter().enumerate() {
            let start_row = seg.visual_from.min(local_n);
            start_next[s] = start_head[start_row];
            start_head[start_row] = s;
            let end_row = if seg_boundary[s]
                .as_ref()
                .is_some_and(|b| b.visual_active_at_end)
            {
                local_n
            } else {
                (seg.last_row + 1).min(local_n)
            };
            end_next[s] = end_head[end_row];
            end_head[end_row] = s;
        }

        const INACTIVE_COL: u32 = u32::MAX;
        let mut active_color: Vec<u32> = vec![INACTIVE_COL; width as usize];
        let mut active_count: usize = 0;
        let mut visual_rows = Vec::with_capacity(local_n);

        #[cfg(test)]
        {
            for (col, col_segs) in placed_cols_check.iter().enumerate() {
                for pair in col_segs.windows(2) {
                    let prev_end = effective_until(pair[0], &segments[pair[0]]);
                    let next_start = segments[pair[1]].alloc_from;
                    assert!(
                        prev_end < next_start,
                        "column {col} overlap between seg {} (end={prev_end}) and seg {} (start={next_start})",
                        pair[0],
                        pair[1]
                    );
                }
            }
        }

        for i in 0..local_n {
            let mut s = end_head[i];
            while s != NONE_SEG {
                let col = segments[s].column as usize;
                if active_color[col] != INACTIVE_COL {
                    active_color[col] = INACTIVE_COL;
                    active_count -= 1;
                }
                s = end_next[s];
            }
            let mut s = start_head[i];
            while s != NONE_SEG {
                let col = segments[s].column as usize;
                if active_color[col] != INACTIVE_COL {
                    #[cfg(test)]
                    PASS3_OVERLAP_FALLBACKS.with(|cnt| cnt.set(cnt.get() + 1));
                    return PrefixAttempt::Fallback;
                }
                active_count += 1;
                active_color[col] = segments[s].color;
                s = start_next[s];
            }

            #[cfg(test)]
            {
                for (col, col_segs) in placed_cols_check.iter().enumerate() {
                    let helper_active = col_active_at(
                        col_segs,
                        &segments,
                        |s| effective_until(s, &segments[s]),
                        |s| effective_visual_end(s, &segments[s]),
                        i,
                    );
                    let pass3_active = active_color[col] != INACTIVE_COL;
                    assert_eq!(
                        helper_active, pass3_active,
                        "col_active_at parity mismatch at row {i}, col {col}"
                    );
                }
            }

            let seg = &segments[seg_of_row[i]];
            let lane = seg.column;
            let color = seg.color;

            let mut active_lanes = Vec::with_capacity(active_count);
            let mut active_lane_colors = Vec::with_capacity(active_count);
            for (col, &lane_color) in active_color.iter().enumerate() {
                if lane_color != INACTIVE_COL {
                    active_lanes.push(col as u32);
                    active_lane_colors.push(lane_color);
                }
            }

            let specs = &conn_specs_flat[conn_offsets[i]..conn_offsets[i + 1]];
            let mut connections = Vec::with_capacity(specs.len());
            for (k_idx, spec) in specs.iter().enumerate() {
                connections.push(match spec {
                    LocalConnSpec::Dangling => LaneConnection {
                        from_lane: lane,
                        to_lane: lane,
                        to_row_offset: 1,
                        is_merge: k_idx > 0,
                        color_index: color,
                        is_dangling: true,
                    },
                    LocalConnSpec::Edge {
                        segment,
                        target_row,
                    } => LaneConnection {
                        from_lane: lane,
                        to_lane: segments[*segment].column,
                        to_row_offset: (target_row - i) as u32,
                        is_merge: k_idx > 0,
                        color_index: if k_idx == 0 {
                            color
                        } else {
                            segments[*segment].color
                        },
                        is_dangling: false,
                    },
                    LocalConnSpec::BoundaryFixed {
                        target_lane,
                        target_color,
                        target_row,
                    } => LaneConnection {
                        from_lane: lane,
                        to_lane: *target_lane,
                        to_row_offset: (target_row - i) as u32,
                        is_merge: k_idx > 0,
                        color_index: if k_idx == 0 { color } else { *target_color },
                        is_dangling: false,
                    },
                });
            }

            if i < k {
                let commit = &prefix[i];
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
                    collapsed_run: None,
                    supernode: None,
                });
            } else {
                let old_row = cached.row(replace_old_prefix + (i - k));
                visual_rows.push(VisualCommitRow {
                    id: old_row.id.to_string(),
                    parent_ids: old_row.parent_ids.to_vec(),
                    summary: old_row.summary.to_string(),
                    author_name: old_row.author_name.to_string(),
                    author_email: old_row.author_email.to_string(),
                    timestamp: old_row.timestamp,
                    lane,
                    color_index: color,
                    active_lanes,
                    active_lane_colors,
                    connections,
                    is_merge: old_row.is_merge,
                    is_root: old_row.is_root,
                    is_mainline: seg_of_row[i] == MAINLINE_SEGMENT,
                    collapsed_run: old_row.collapsed_run.cloned(),
                    supernode: old_row.supernode.cloned(),
                });
            }
        }

        // Verify exact active-lane convergence at the boundary row `c - 1`.
        if c > replace_old_prefix {
            let boundary_row = &visual_rows[local_n - 1];
            let (cached_lanes, cached_colors) = cached.active_lanes_at(c - 1);
            if boundary_row.active_lanes != cached_lanes
                || boundary_row.active_lane_colors != cached_colors
            {
                return PrefixAttempt::RetryAt(c + 1);
            }
        }

        let prev_max_lane = frontier.map_or(0, |f| f.max_lane);
        PrefixAttempt::Converged(PrefixSolveResult {
            prefix_rows: visual_rows,
            added_count: k,
            replaced_old_prefix: replace_old_prefix,
            converged_at_old_row: c,
            kept_suffix_end: m_kept,
            frontier: SolverFrontier {
                palette_size: self.palette_size,
                max_lane: prev_max_lane.max(width.saturating_sub(1)),
            },
        })
    }
}

enum PrefixAttempt {
    Converged(PrefixSolveResult),
    RetryAt(usize),
    Fallback,
}

struct CachedRowRef<'a> {
    id: &'a str,
    parent_ids: &'a [String],
    summary: &'a str,
    author_name: &'a str,
    author_email: &'a str,
    timestamp: i64,
    lane: u32,
    color_index: u32,
    connections: &'a [LaneConnection],
    is_merge: bool,
    is_root: bool,
    is_mainline: bool,
    collapsed_run: Option<&'a CollapsedLinearRun>,
    supernode: Option<&'a SupernodeMetadata>,
}

trait CachedPrefixSource {
    fn len(&self) -> usize;
    fn row(&self, idx: usize) -> CachedRowRef<'_>;
    fn is_lane_active_at(&self, row_idx: usize, lane: u32) -> bool;
    fn active_lanes_at(&self, row_idx: usize) -> (Vec<u32>, Vec<u32>);
}

struct DenseCachedRows<'a>(&'a [VisualCommitRow]);

impl CachedPrefixSource for DenseCachedRows<'_> {
    #[inline]
    fn len(&self) -> usize {
        self.0.len()
    }

    #[inline]
    fn row(&self, idx: usize) -> CachedRowRef<'_> {
        let r = &self.0[idx];
        CachedRowRef {
            id: r.id.as_str(),
            parent_ids: &r.parent_ids,
            summary: r.summary.as_str(),
            author_name: r.author_name.as_str(),
            author_email: r.author_email.as_str(),
            timestamp: r.timestamp,
            lane: r.lane,
            color_index: r.color_index,
            connections: &r.connections,
            is_merge: r.is_merge,
            is_root: r.is_root,
            is_mainline: r.is_mainline,
            collapsed_run: r.collapsed_run.as_ref(),
            supernode: r.supernode.as_ref(),
        }
    }

    #[inline]
    fn is_lane_active_at(&self, row_idx: usize, lane: u32) -> bool {
        self.0[row_idx].active_lanes.contains(&lane)
    }

    #[inline]
    fn active_lanes_at(&self, row_idx: usize) -> (Vec<u32>, Vec<u32>) {
        let r = &self.0[row_idx];
        (r.active_lanes.clone(), r.active_lane_colors.clone())
    }
}

impl CachedPrefixSource for crate::graph::SolvedGraphSession {
    #[inline]
    fn len(&self) -> usize {
        self.len()
    }

    #[inline]
    fn row(&self, idx: usize) -> CachedRowRef<'_> {
        let r = self
            .row(idx)
            .expect("CachedPrefixSource::row index must be in bounds");
        CachedRowRef {
            id: r.id.as_str(),
            parent_ids: &r.parent_ids,
            summary: r.summary.as_str(),
            author_name: r.author_name.as_str(),
            author_email: r.author_email.as_str(),
            timestamp: r.timestamp,
            lane: r.lane,
            color_index: r.color_index,
            connections: &r.connections,
            is_merge: r.is_merge,
            is_root: r.is_root,
            is_mainline: r.is_mainline,
            collapsed_run: r.collapsed_run.as_ref(),
            supernode: r.supernode.as_ref(),
        }
    }

    #[inline]
    fn is_lane_active_at(&self, row_idx: usize, lane: u32) -> bool {
        self.is_lane_active_at(row_idx, lane)
    }

    #[inline]
    fn active_lanes_at(&self, row_idx: usize) -> (Vec<u32>, Vec<u32>) {
        self.active_lanes_at(row_idx)
    }
}

struct SparseCachedRows<'a> {
    rows: &'a [SolvedCommitRow],
    segments: &'a [LaneSegment],
    max_end_prefix: &'a [u32],
}

impl CachedPrefixSource for SparseCachedRows<'_> {
    #[inline]
    fn len(&self) -> usize {
        self.rows.len()
    }

    #[inline]
    fn row(&self, idx: usize) -> CachedRowRef<'_> {
        let r = &self.rows[idx];
        CachedRowRef {
            id: r.id.as_str(),
            parent_ids: &r.parent_ids,
            summary: r.summary.as_str(),
            author_name: r.author_name.as_str(),
            author_email: r.author_email.as_str(),
            timestamp: r.timestamp,
            lane: r.lane,
            color_index: r.color_index,
            connections: &r.connections,
            is_merge: r.is_merge,
            is_root: r.is_root,
            is_mainline: r.is_mainline,
            collapsed_run: r.collapsed_run.as_ref(),
            supernode: r.supernode.as_ref(),
        }
    }

    #[inline]
    fn is_lane_active_at(&self, row_idx: usize, lane: u32) -> bool {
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

    #[inline]
    fn active_lanes_at(&self, row_idx: usize) -> (Vec<u32>, Vec<u32>) {
        let target = row_idx as u32;
        let hi = self.segments.partition_point(|s| s.start_row <= target);
        let mut active: Vec<(u32, u32)> = Vec::new();
        let mut idx = hi;
        while idx > 0 {
            idx -= 1;
            if self.max_end_prefix[idx] <= target {
                break;
            }
            let seg = &self.segments[idx];
            if seg.end_row_excl > target {
                active.push((seg.column, seg.color));
            }
        }
        active.sort_unstable_by_key(|&(col, _)| col);
        let mut lanes = Vec::with_capacity(active.len());
        let mut colors = Vec::with_capacity(active.len());
        for (col, color) in active {
            lanes.push(col);
            colors.push(color);
        }
        (lanes, colors)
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

#[cfg(test)]
thread_local! {
    static PASS3_OVERLAP_FALLBACKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Returns true if any segment placed on a column overlaps `[start, until]`.
#[inline]
fn col_overlaps(
    col_segs: &[usize],
    segments: &[Segment],
    alloc_end: impl Fn(usize) -> usize,
    start: usize,
    until: usize,
) -> bool {
    let idx = col_segs.partition_point(|&s| alloc_end(s) < start);
    col_segs
        .get(idx)
        .is_some_and(|&s| segments[s].alloc_from <= until)
}

/// Returns true if a column has a visually active lane on `row`.
#[inline]
fn col_active_at(
    col_segs: &[usize],
    segments: &[Segment],
    alloc_end: impl Fn(usize) -> usize,
    visual_end: impl Fn(usize) -> usize,
    row: usize,
) -> bool {
    let idx = col_segs.partition_point(|&s| alloc_end(s) < row);
    col_segs.get(idx).is_some_and(|&s| {
        let seg = &segments[s];
        seg.visual_from <= row && row <= visual_end(s)
    })
}

/// Counts horizontal crossings for placing a segment on `col` across all
/// `(anchor_col, check_row)` pairs using exact visual occupancy at each
/// anchor's own row.
#[cfg_attr(not(any(test, debug_assertions)), allow(dead_code))]
#[inline]
fn crossing_cost_at_rows(
    col: u32,
    anchors: &[(u32, usize)],
    placed_cols: &[Vec<usize>],
    segments: &[Segment],
    alloc_end: impl Fn(usize) -> usize,
    visual_end: impl Fn(usize) -> usize,
) -> usize {
    let mut cost = 0usize;
    for &(anchor_col, check_row) in anchors {
        let lo = col.min(anchor_col) as usize;
        let hi = col.max(anchor_col) as usize;
        if lo + 1 < hi {
            let hi_clamped = hi.min(placed_cols.len());
            for col_segs in &placed_cols[(lo + 1)..hi_clamped] {
                if col_active_at(col_segs, segments, &alloc_end, &visual_end, check_row) {
                    cost += 1;
                }
            }
        }
    }
    cost
}

/// Builds a direct prefix-sum array of length `placed_cols.len() + 1` where
/// `prefix[c + 1] - prefix[c]` is `1` iff column `c` is visually active on
/// `row`. Used as the bounded-memory fallback when the Fenwick cache cap is
/// reached and for wide (`width > 128`) `choose_free_column` queries.
fn build_row_occupancy_prefix(
    row: usize,
    placed_cols: &[Vec<usize>],
    segments: &[Segment],
    alloc_end: impl Fn(usize) -> usize,
    visual_end: impl Fn(usize) -> usize,
) -> Vec<u32> {
    let mut prefix = Vec::with_capacity(placed_cols.len() + 1);
    prefix.push(0);
    let mut acc = 0u32;
    for col_segs in placed_cols {
        if col_active_at(col_segs, segments, &alloc_end, &visual_end, row) {
            acc += 1;
        }
        prefix.push(acc);
    }
    prefix
}

/// Mutable 1-indexed Fenwick tree (Binary Indexed Tree) storing exact binary
/// visual occupancy (`0` or `1`) across columns `0..width` at a single row.
///
/// Built in `O(W log N)` from `placed_cols`, queried for range sums in
/// `O(log W)`, and updated in place in `O(log W)` whenever a segment relocates.
struct RowOccupancyFenwick {
    width: usize,
    tree: Vec<i32>,
}

impl RowOccupancyFenwick {
    fn from_placed_cols(
        row: usize,
        placed_cols: &[Vec<usize>],
        segments: &[Segment],
        alloc_end: impl Fn(usize) -> usize,
        visual_end: impl Fn(usize) -> usize,
    ) -> Self {
        let width = placed_cols.len();
        let mut tree = vec![0i32; width + 1];
        for (c, col_segs) in placed_cols.iter().enumerate() {
            if col_active_at(col_segs, segments, &alloc_end, &visual_end, row) {
                tree[c + 1] = 1;
            }
        }
        // Linear-time Fenwick tree construction from leaf occupancy counts.
        for i in 1..=width {
            let parent = i + i.isolate_lowest_one();
            if parent <= width {
                tree[parent] += tree[i];
            }
        }
        Self { width, tree }
    }

    #[inline]
    fn add(&mut self, col: usize, delta: i32) {
        debug_assert!(col < self.width);
        let mut i = col + 1;
        while i <= self.width {
            self.tree[i] += delta;
            i += i.isolate_lowest_one();
        }
    }

    #[inline]
    fn prefix_sum(&self, count: usize) -> usize {
        let mut sum = 0i32;
        let mut i = count.min(self.width);
        while i > 0 {
            sum += self.tree[i];
            i &= i - 1;
        }
        debug_assert!(sum >= 0, "Fenwick occupancy prefix sum underflowed: {sum}");
        sum as usize
    }

    /// Returns the number of visually active columns in `start..end`.
    #[inline]
    fn range_sum(&self, start: usize, end: usize) -> usize {
        let end = end.min(self.width);
        if start >= end {
            return 0;
        }
        self.prefix_sum(end) - self.prefix_sum(start)
    }
}

/// Hard cap on cached anchor rows in [`RowOccupancyCache`].
const MAX_ROW_OCCUPANCY_CACHE_ENTRIES: usize = 1024;
/// Hard cap on heap memory (bytes) held by [`RowOccupancyCache`] across a
/// deferred-close refinement pass.
const MAX_ROW_OCCUPANCY_CACHE_BYTES: usize = 2 * 1024 * 1024;

/// On-demand, memory-bounded cache of per-row [`RowOccupancyFenwick`] trees
/// keyed by row index in a [`BTreeMap`] so segment relocations update only the
/// cached rows intersecting `[visual_from, visual_end]` in `O(log C + K log W)`.
struct RowOccupancyCache {
    width: usize,
    max_entries: usize,
    rows: BTreeMap<usize, RowOccupancyFenwick>,
}

/// Occupancy lookup source for one anchor row during a single segment's
/// candidate evaluation: either a cached Fenwick tree or a temporary
/// per-segment prefix sum when the cache cap is reached.
enum AnchorOccupancy<'a> {
    Cached(&'a RowOccupancyFenwick),
    Prefix(Vec<u32>),
}

impl AnchorOccupancy<'_> {
    #[inline]
    fn range_sum(&self, start: usize, end: usize) -> usize {
        match self {
            Self::Cached(tree) => tree.range_sum(start, end),
            Self::Prefix(prefix) => {
                let end = end.min(prefix.len().saturating_sub(1));
                if start >= end {
                    0
                } else {
                    (prefix[end] - prefix[start]) as usize
                }
            }
        }
    }
}

impl RowOccupancyCache {
    fn new(width: usize) -> Self {
        let bytes_per_row = width
            .saturating_add(1)
            .saturating_mul(std::mem::size_of::<i32>())
            .max(1);
        let max_entries =
            (MAX_ROW_OCCUPANCY_CACHE_BYTES / bytes_per_row).min(MAX_ROW_OCCUPANCY_CACHE_ENTRIES);
        Self::with_max_entries(width, max_entries)
    }

    fn with_max_entries(width: usize, max_entries: usize) -> Self {
        Self {
            width,
            max_entries,
            rows: BTreeMap::new(),
        }
    }

    /// Populates `row` in the cache if it is not already present and the cache
    /// has remaining capacity.
    fn ensure_row(
        &mut self,
        row: usize,
        placed_cols: &[Vec<usize>],
        segments: &[Segment],
        alloc_end: impl Fn(usize) -> usize,
        visual_end: impl Fn(usize) -> usize,
    ) {
        if self.rows.len() >= self.max_entries || self.rows.contains_key(&row) {
            return;
        }
        let tree = RowOccupancyFenwick::from_placed_cols(
            row,
            placed_cols,
            segments,
            alloc_end,
            visual_end,
        );
        self.rows.insert(row, tree);
    }

    /// Resolves occupancy for `row`, borrowing the cached Fenwick tree when
    /// present or falling back to a direct per-segment prefix sum when the
    /// cache cap has been reached.
    fn anchor_occupancy(
        &self,
        row: usize,
        placed_cols: &[Vec<usize>],
        segments: &[Segment],
        alloc_end: impl Fn(usize) -> usize,
        visual_end: impl Fn(usize) -> usize,
    ) -> AnchorOccupancy<'_> {
        if let Some(tree) = self.rows.get(&row) {
            AnchorOccupancy::Cached(tree)
        } else {
            AnchorOccupancy::Prefix(build_row_occupancy_prefix(
                row,
                placed_cols,
                segments,
                alloc_end,
                visual_end,
            ))
        }
    }

    /// Updates all cached rows intersecting a relocated segment's visual span
    /// `[vis_from, vis_end]` in place from `old_col` to `new_col`.
    fn relocate_segment(&mut self, vis_from: usize, vis_end: usize, old_col: u32, new_col: u32) {
        if vis_from > vis_end || old_col == new_col || self.rows.is_empty() {
            return;
        }
        let old_col = old_col as usize;
        let new_col = new_col as usize;
        debug_assert!(old_col < self.width && new_col < self.width);
        for tree in self.rows.range_mut(vis_from..=vis_end).map(|(_, t)| t) {
            tree.add(old_col, -1);
            tree.add(new_col, 1);
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.rows.len()
    }
}

/// Evaluates horizontal crossings for placing a segment on `col` against
/// pre-resolved `(anchor_col, AnchorOccupancy)` pairs.
#[inline]
fn crossing_cost_with_occupancy(
    col: u32,
    anchors: &[Option<(u32, AnchorOccupancy<'_>)>],
    width: usize,
) -> usize {
    let mut cost = 0usize;
    for anchor in anchors.iter().flatten() {
        let (anchor_col, occupancy) = anchor;
        let lo = col.min(*anchor_col) as usize;
        let hi = (col.max(*anchor_col) as usize).min(width);
        if lo + 1 < hi {
            cost += occupancy.range_sum(lo + 1, hi);
        }
    }
    cost
}

/// Shared bounded, deterministic deferred-close refinement used by both
/// `solve_sparse_internal` and `try_solve_prefix_at`.
///
/// Only relocates segments in `deferred_close` into existing non-overlapping
/// columns in `1..width` (preserving peak width and leaving Phase 2a hinted
/// segments untouched), evaluating candidate crossing costs through a shared
/// [`RowOccupancyCache`] kept synchronized on every relocation.
fn refine_deferred_close_segments(
    deferred_close: &[usize],
    width: u32,
    placed_cols: &mut [Vec<usize>],
    segments: &mut [Segment],
    alloc_end: impl Fn(usize, &Segment) -> usize,
    visual_end: impl Fn(usize, &Segment) -> usize,
) {
    if deferred_close.is_empty() || width <= 2 {
        return;
    }
    const MAX_REFINEMENT_PASSES: usize = 2;
    let width_usize = width as usize;
    let mut occupancy_cache = RowOccupancyCache::new(width_usize);

    for _pass in 0..MAX_REFINEMENT_PASSES {
        let mut moved_any = false;
        for &s in deferred_close {
            let cur_col = segments[s].column;
            let start = segments[s].alloc_from;
            let until = alloc_end(s, &segments[s]);

            let mut anchors = [(0u32, 0usize); 2];
            let mut anchor_len = 0usize;
            if let Some(p) = segments[s].spawn_from {
                anchors[anchor_len] = (segments[p].column, start);
                anchor_len += 1;
            }
            if let Some(t) = segments[s].close_into {
                let close_row = segments[s].close_target.unwrap_or(segments[s].last_row);
                anchors[anchor_len] = (segments[t].column, close_row);
                anchor_len += 1;
            }
            if anchor_len == 0 {
                continue;
            }
            let anchors = &anchors[..anchor_len];

            for &(_, check_row) in anchors {
                occupancy_cache.ensure_row(
                    check_row,
                    placed_cols,
                    segments,
                    |idx| alloc_end(idx, &segments[idx]),
                    |idx| visual_end(idx, &segments[idx]),
                );
            }

            let mut resolved_anchors: [Option<(u32, AnchorOccupancy<'_>)>; 2] = [None, None];
            for (slot, &(anchor_col, check_row)) in anchors.iter().enumerate() {
                let occ = occupancy_cache.anchor_occupancy(
                    check_row,
                    placed_cols,
                    segments,
                    |idx| alloc_end(idx, &segments[idx]),
                    |idx| visual_end(idx, &segments[idx]),
                );
                resolved_anchors[slot] = Some((anchor_col, occ));
            }
            let resolved_slice = &resolved_anchors[..anchor_len];

            let cur_cost = crossing_cost_with_occupancy(cur_col, resolved_slice, width_usize);
            #[cfg(debug_assertions)]
            {
                let direct_cost = crossing_cost_at_rows(
                    cur_col,
                    anchors,
                    placed_cols,
                    segments,
                    |idx| alloc_end(idx, &segments[idx]),
                    |idx| visual_end(idx, &segments[idx]),
                );
                debug_assert_eq!(
                    cur_cost, direct_cost,
                    "RowOccupancyCache mismatch vs crossing_cost_at_rows for segment {s} at col {cur_col}"
                );
            }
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
                    segments,
                    |idx| alloc_end(idx, &segments[idx]),
                    start,
                    until,
                ) {
                    return;
                }
                let cost = crossing_cost_with_occupancy(cand, resolved_slice, width_usize);
                if cost < cur_cost {
                    match best {
                        None => best = Some((cost, cand)),
                        Some((best_cost, best_col))
                            if cost < best_cost || (cost == best_cost && cand < best_col) =>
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

            drop(resolved_anchors);

            if let Some((_, best_col)) = best {
                let vis_from = segments[s].visual_from;
                let vis_end = visual_end(s, &segments[s]);
                remove_placed_segment(&mut placed_cols[cur_col as usize], s);
                insert_placed_segment(&mut placed_cols[best_col as usize], s, segments);
                segments[s].column = best_col;
                occupancy_cache.relocate_segment(vis_from, vis_end, cur_col, best_col);
                moved_any = true;
            }
        }
        if !moved_any {
            break;
        }
    }
}

/// Computes a deterministic 64-bit FNV-1a seed from a segment's first commit ID
/// so saturated-palette color assignment depends only on segment-local state.
#[inline]
fn segment_color_seed(commit_id: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in commit_id.as_bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Deterministic segment-local fallback color when every palette slot is
/// concurrently in use. Independent of the global color cursor so saturated
/// histories remain shift-invariant for incremental prefix convergence, and
/// always avoids `mainline_color` (when `palette > 1`) and `spawn_parent_color`
/// (when `palette > 2`).
#[inline]
fn saturated_non_mainline_color(
    color_seed: u64,
    column: u32,
    palette: usize,
    mainline_color: u32,
    avoid: Option<u32>,
    spawn_parent_color: Option<u32>,
) -> u32 {
    if palette <= 1 {
        return mainline_color;
    }
    let non_mainline = palette - 1;
    let mut h = color_seed ^ u64::from(column).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    h = (h ^ (h >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h = (h ^ (h >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^= h >> 31;
    let start_slot = (h as usize) % non_mainline;
    for step in 0..non_mainline {
        let candidate =
            ((mainline_color as usize + 1 + (start_slot + step) % non_mainline) % palette) as u32;
        if avoid != Some(candidate) && spawn_parent_color != Some(candidate) {
            return candidate;
        }
    }
    for step in 0..non_mainline {
        let candidate =
            ((mainline_color as usize + 1 + (start_slot + step) % non_mainline) % palette) as u32;
        if spawn_parent_color != Some(candidate) {
            return candidate;
        }
    }
    ((mainline_color as usize + 1 + start_slot) % palette) as u32
}

/// Appends `[start, until]` in ascending `start` order, coalescing overlapping
/// intervals so [`intervals_overlap`] binary search remains valid even when
/// multiple concurrently active hinted segments share a palette color.
#[inline]
fn insert_merged_interval(intervals: &mut Vec<(usize, usize)>, start: usize, until: usize) {
    if let Some((_, prev_until)) = intervals.last_mut() {
        if *prev_until >= start {
            *prev_until = (*prev_until).max(until);
            return;
        }
    }
    intervals.push((start, until));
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
#[inline]
#[allow(clippy::too_many_arguments)]
fn choose_free_column(
    free: &BTreeSet<u32>,
    placed_cols: &[Vec<usize>],
    segments: &[Segment],
    alloc_end: impl Fn(usize) -> usize,
    visual_end: impl Fn(usize) -> usize,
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
    // sums on the stack so evaluating every free candidate is O(1). For wider
    // graphs (> 128), build heap prefix sums once per anchor so wide candidate
    // scans never fall back to quadratic per-candidate column rescans.
    let width = placed_cols.len();
    let use_stack_prefix = width <= 128;
    let mut stack_prefix = [[0u32; 129]; 2];
    let mut heap_prefix: [Vec<u32>; 2] = [Vec::new(), Vec::new()];
    if use_stack_prefix {
        for (a_idx, &(_, check_row)) in anchors.iter().enumerate() {
            let row_prefix = &mut stack_prefix[a_idx];
            let mut acc = 0u32;
            row_prefix[0] = 0;
            for (c, col_segs) in placed_cols.iter().enumerate() {
                if col_active_at(col_segs, segments, &alloc_end, &visual_end, check_row) {
                    acc += 1;
                }
                row_prefix[c + 1] = acc;
            }
        }
    } else {
        for (a_idx, &(_, check_row)) in anchors.iter().enumerate() {
            heap_prefix[a_idx] = build_row_occupancy_prefix(
                check_row,
                placed_cols,
                segments,
                &alloc_end,
                &visual_end,
            );
        }
    }

    let crossing_cost = |col: u32| -> usize {
        let mut cost = 0usize;
        for (a_idx, &(anchor_col, _)) in anchors.iter().enumerate() {
            let lo = col.min(anchor_col) as usize;
            let hi = (col.max(anchor_col) as usize).min(width);
            if lo + 1 < hi {
                if use_stack_prefix {
                    cost += (stack_prefix[a_idx][hi] - stack_prefix[a_idx][lo + 1]) as usize;
                } else {
                    cost += (heap_prefix[a_idx][hi] - heap_prefix[a_idx][lo + 1]) as usize;
                }
            }
        }
        cost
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

    /// Regression test: deferred-close refinement in `try_solve_prefix_at` must
    /// not relocate a segment onto a column occupied by a boundary-crossing lane
    /// whose raw `alloc_until` ended earlier than the relocated segment's start.
    #[test]
    fn test_solve_prefix_deferred_close_does_not_collide_with_boundary_lane() {
        // Base graph (cached):
        // - `m_top` -> `m_merge` -> `m_mid` -> `m_bot`: mainline (col 0).
        // - `b0` -> `b_bot`: boundary-crossing branch on col 1 (`b0` is above
        //   `m_merge` and `b_bot` is below convergence boundary `c`).
        // - `m_merge` (col 0, after `b0`) spawns `d0` (`spawn_from = col 0`).
        // - `d0` -> `shared`: deferred-close segment `D` closing into `t0`
        //   (`t0` is born after `d0`, so `T > D`).
        // - `c_reuse_d` / `c_reuse_t`: reuse `d0`/`t0`'s columns lower in the
        //   cached window so `p_d`/`p_t` steal their hints, leaving both
        //   unallocated in Phase 2a and pushing `d0` into `deferred_close`.
        // - In deferred-close refinement, `d0` has anchor `(col 0, m_merge)`
        //   where cols 1..4 are active, and anchor `(t0.col, shared)` where
        //   fewer lanes are active. Unfixed `col_overlaps` sees `b0.alloc_until
        //   < d0.alloc_from` and relocates `d0` onto `b0`'s column (col 1)!
        let base = vec![
            make_commit("m_top", vec!["m_merge"]),
            make_commit("b0", vec!["b_bot"]),
            make_commit("m_merge", vec!["m_mid", "d0"]),
            make_commit("u_end", vec![]),
            make_commit("d0", vec!["d1"]),
            make_commit("t0", vec!["shared"]),
            make_commit("d1", vec!["shared"]),
            make_commit("shared", vec![]),
            make_commit("c_reuse_d", vec!["c_reuse_d2"]),
            make_commit("c_reuse_t", vec![]),
            make_commit("c_reuse_d2", vec![]),
            make_commit("m_mid", vec!["m_pad1"]),
            make_commit("m_pad1", vec!["m_pad2"]),
            make_commit("m_pad2", vec!["m_pad3"]),
            make_commit("m_pad3", vec!["m_bot"]),
            make_commit("b_bot", vec!["m_bot"]),
            make_commit("m_bot", vec![]),
        ];
        let h = hint(&["m_top"], None);
        let cached = LaneSolver::new(12).solve_with_mainline(&base, &h);
        let b_lane = lane_of(&cached, "b0");
        assert_eq!(
            b_lane,
            lane_of(&cached, "b_bot"),
            "precondition: b0 and b_bot share one boundary-crossing lane"
        );
        assert_ne!(b_lane, MAINLINE_COLUMN);
        assert_eq!(lane_of(&cached, "c_reuse_d"), lane_of(&cached, "d0"));
        assert_eq!(lane_of(&cached, "c_reuse_t"), lane_of(&cached, "t0"));

        let prefix = vec![
            make_commit("p_d", vec!["c_reuse_d2"]),
            make_commit("p_t", vec!["c_reuse_t"]),
            make_commit("p_u", vec!["u_end"]),
            make_commit("p_u2", vec!["u_end"]),
        ];

        PASS3_OVERLAP_FALLBACKS.with(|cnt| cnt.set(0));
        let res = LaneSolver::new(12)
            .solve_incremental_prefix(&prefix, &cached, 100, &h, Some("m_top"), None)
            .expect("solve_incremental_prefix must converge without falling back");
        assert_eq!(
            PASS3_OVERLAP_FALLBACKS.with(|cnt| cnt.get()),
            0,
            "Pass 3 overlap fallback must not trigger on a valid layout"
        );

        let b_bot_old_idx = cached
            .iter()
            .position(|r| r.id == "b_bot")
            .expect("b_bot in cached");
        assert!(
            res.converged_at_old_row <= b_bot_old_idx,
            "precondition: b0 -> b_bot must cross convergence boundary {}",
            res.converged_at_old_row
        );

        let b0_idx = res
            .prefix_rows
            .iter()
            .position(|r| r.id == "b0")
            .expect("b0 must be in prefix_rows");

        // Every row from `b0` through the end of `prefix_rows` must keep
        // `b_lane` visually active, and no other commit after `b0` may be
        // placed on `b_lane`.
        for row in &res.prefix_rows[b0_idx..] {
            assert!(
                row.active_lanes.contains(&b_lane),
                "boundary-crossing lane {b_lane} was erased at row {}",
                row.id
            );
            if row.id != "b0" {
                assert_ne!(
                    row.lane, b_lane,
                    "commit {} collided with boundary-crossing lane {b_lane}",
                    row.id
                );
            }
        }
    }

    /// Directly verifies that `col_overlaps`, `col_active_at`, and
    /// `crossing_cost_at_rows` honor explicit `alloc_end` and `visual_end`
    /// closures for boundary-crossing segments past `last_row`.
    #[test]
    fn test_col_overlaps_and_col_active_at_respect_lifetime_closures() {
        // Segment 0: mainline on col 0 (0..=10).
        // Segment 1: boundary-crossing branch on col 1 with `last_row = 3`
        //            but `visual_active_at_end = true` (extended to window_end = 10,
        //            alloc_end = 11).
        let mut mainline = Segment::new(0, 0, 10);
        mainline.pinned = true;
        let boundary_seg = Segment::new(2, 2, 3);
        let segments = vec![mainline, boundary_seg];
        let placed_cols = vec![vec![0usize], vec![1usize]];

        let window_end = 10usize;
        let local_n = 11usize;
        let boundary_alloc_end = |s: usize| {
            if s == 1 {
                local_n
            } else {
                segments[s].alloc_until(window_end)
            }
        };
        let boundary_visual_end = |s: usize| {
            if s == 1 {
                window_end
            } else {
                segments[s].last_row
            }
        };

        // Raw `alloc_until` would miss `[5, 8]`, whereas `boundary_alloc_end`
        // detects the overlap with the boundary-crossing lane.
        assert!(col_overlaps(
            &placed_cols[1],
            &segments,
            boundary_alloc_end,
            5,
            8
        ));
        assert!(!col_overlaps(
            &placed_cols[1],
            &segments,
            |s| segments[s].alloc_until(window_end),
            5,
            8
        ));

        // Past `last_row = 3`, `col_active_at` must return `true` through
        // `window_end = 10` when `visual_end` extends to `window_end`.
        for row in 2..=window_end {
            assert!(
                col_active_at(
                    &placed_cols[1],
                    &segments,
                    boundary_alloc_end,
                    boundary_visual_end,
                    row
                ),
                "boundary lane must be visually active at row {row}"
            );
        }
        assert!(!col_active_at(
            &placed_cols[1],
            &segments,
            boundary_alloc_end,
            boundary_visual_end,
            1
        ));

        // `crossing_cost_at_rows` between col 0 and col 2 at row 7 (past
        // `last_row = 3`) must count col 1 as an active crossing.
        let cost = crossing_cost_at_rows(
            2,
            &[(0, 7)],
            &placed_cols,
            &segments,
            boundary_alloc_end,
            boundary_visual_end,
        );
        assert_eq!(cost, 1);
    }

    /// Seeded property test over 250 randomized DAG + incremental prefix cases.
    /// Verifies zero column overlaps, zero Pass 3 overlap fallback triggers,
    /// exact `col_active_at` parity with Pass 3 `active_lanes` (checked inside
    /// `try_solve_prefix_at` under `#[cfg(test)]`), and boundary lane continuity.
    #[test]
    fn test_solve_prefix_seeded_property_no_overlaps_and_visual_parity() {
        struct SplitMix64(u64);
        impl SplitMix64 {
            fn next_u64(&mut self) -> u64 {
                self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
                let mut z = self.0;
                z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
                z ^ (z >> 31)
            }
            fn range(&mut self, upper: usize) -> usize {
                (self.next_u64() as usize) % upper
            }
        }

        const CASES: usize = 250;
        let mut rng = SplitMix64(0x5eed_cafe_1234_5678);
        let mut converged_count = 0usize;
        let mut boundary_past_last_row_cases = 0usize;

        PASS3_OVERLAP_FALLBACKS.with(|cnt| cnt.set(0));

        for case in 0..CASES {
            let base_len = 14 + rng.range(18); // 14..31 commits
            let palette = 8 + (rng.range(3) as u32) * 4; // 8, 12, or 16

            // Pick mainline positions (always starts at 0 and ends at base_len - 1).
            let mut ml_positions = vec![0usize];
            let mut pos = 0usize;
            while pos + 2 < base_len {
                let step = 1 + rng.range(4);
                pos = (pos + step).min(base_len - 1);
                ml_positions.push(pos);
            }
            if *ml_positions.last().unwrap() != base_len - 1 {
                ml_positions.push(base_len - 1);
            }

            let id_of = |idx: usize| format!("c{case}_{idx}");
            let mut base: Vec<RawCommitNode> = Vec::with_capacity(base_len);
            for i in 0..base_len {
                let mut parents: Vec<String> = Vec::new();
                if let Some(ml_idx) = ml_positions.iter().position(|&p| p == i) {
                    if let Some(&next_ml) = ml_positions.get(ml_idx + 1) {
                        parents.push(id_of(next_ml));
                        // Occasionally make mainline a merge commit spawning a side branch.
                        if i + 1 < next_ml && rng.range(3) == 0 {
                            let target = i + 1 + rng.range(next_ml - i - 1);
                            parents.push(id_of(target));
                        }
                    }
                } else if i + 1 < base_len {
                    // Side commit: sometimes create a long boundary-crossing edge
                    // reaching near the bottom of the base window, sometimes a
                    // short local edge or shared ancestor, sometimes a root.
                    let mode = rng.range(10);
                    if mode < 2 && i < base_len / 2 {
                        let tail_start = (base_len * 3) / 4;
                        let target = tail_start + rng.range(base_len - tail_start);
                        parents.push(id_of(target));
                    } else if mode < 8 {
                        let max_span = (base_len - 1 - i).min(6);
                        let target = i + 1 + rng.range(max_span);
                        parents.push(id_of(target));
                        if rng.range(4) == 0 && i + 2 < base_len {
                            let p2 = i + 1 + rng.range(base_len - 1 - i);
                            if id_of(p2) != parents[0] {
                                parents.push(id_of(p2));
                            }
                        }
                    }
                }
                base.push(make_commit(
                    &id_of(i),
                    parents.iter().map(String::as_str).collect(),
                ));
            }

            let old_ml_id = id_of(0);
            let h_base = hint(&[&old_ml_id], None);
            let cached = LaneSolver::new(palette).solve_with_mainline(&base, &h_base);

            // Build an incremental prefix of 1..6 commits attaching to the upper
            // half of `cached` (so boundary-crossing lanes stay below `c`).
            let prefix_len = 1 + rng.range(6);
            let attach_cap = (base_len / 2).max(2);
            let advance_ml = rng.range(2) == 0;
            let p_id_of = |idx: usize| format!("p{case}_{idx}");
            let mut prefix: Vec<RawCommitNode> = Vec::with_capacity(prefix_len);
            for i in 0..prefix_len {
                let mut parents: Vec<String> = Vec::new();
                if i == 0 && advance_ml {
                    parents.push(old_ml_id.clone());
                    if rng.range(3) == 0 {
                        let target = 1 + rng.range(attach_cap - 1);
                        parents.push(id_of(target));
                    }
                } else if rng.range(3) == 0 && i + 1 < prefix_len {
                    let target = i + 1 + rng.range(prefix_len - 1 - i);
                    parents.push(p_id_of(target));
                } else {
                    let target = rng.range(attach_cap);
                    parents.push(id_of(target));
                    if rng.range(4) == 0 && attach_cap > 1 {
                        let p2 = rng.range(attach_cap);
                        if p2 != target {
                            parents.push(id_of(p2));
                        }
                    }
                }
                prefix.push(make_commit(
                    &p_id_of(i),
                    parents.iter().map(String::as_str).collect(),
                ));
            }

            let new_ml_id = if advance_ml {
                p_id_of(0)
            } else {
                old_ml_id.clone()
            };
            let h_new = hint(&[&new_ml_id], None);

            if let Some(res) = LaneSolver::new(palette).solve_incremental_prefix(
                &prefix,
                &cached,
                base_len + prefix_len + 16,
                &h_new,
                Some(&old_ml_id),
                None,
            ) {
                converged_count += 1;
                let k = prefix.len();
                let c = res.converged_at_old_row;
                assert_eq!(res.prefix_rows.len(), k + c);

                // Check whether any non-mainline lane crossed `c` and remained
                // visually active past its last own commit in `prefix_rows`.
                let mut saw_boundary_past_last_row = false;
                if c > 0 && c < cached.len() {
                    let boundary_row = res.prefix_rows.last().unwrap();
                    for &lane in &boundary_row.active_lanes {
                        if lane != MAINLINE_COLUMN && boundary_row.lane != lane {
                            saw_boundary_past_last_row = true;
                            break;
                        }
                    }
                }
                if saw_boundary_past_last_row {
                    boundary_past_last_row_cases += 1;
                }

                // Verify structural invariants on every emitted prefix row.
                for (row_idx, row) in res.prefix_rows.iter().enumerate() {
                    assert_eq!(
                        row.active_lanes.len(),
                        row.active_lane_colors.len(),
                        "case {case} row {row_idx}: active_lanes/colors len mismatch"
                    );
                    assert!(
                        row.active_lanes.windows(2).all(|w| w[0] < w[1]),
                        "case {case} row {row_idx}: active_lanes not strictly sorted"
                    );
                    let pos = row
                        .active_lanes
                        .binary_search(&row.lane)
                        .unwrap_or_else(|_| {
                            panic!(
                                "case {case} row {row_idx} ({}): own lane {} missing from active_lanes {:?}",
                                row.id, row.lane, row.active_lanes
                            )
                        });
                    assert_eq!(
                        row.active_lane_colors[pos], row.color_index,
                        "case {case} row {row_idx} ({}): active_lane_colors mismatch",
                        row.id
                    );

                    for conn in &row.connections {
                        if conn.is_dangling {
                            continue;
                        }
                        let target_combined = row_idx + conn.to_row_offset as usize;
                        let target_lane = if target_combined < res.prefix_rows.len() {
                            res.prefix_rows[target_combined].lane
                        } else {
                            cached[target_combined - k].lane
                        };
                        assert_eq!(
                            conn.to_lane, target_lane,
                            "case {case} row {row_idx} ({}): connection target lane mismatch",
                            row.id
                        );
                    }
                }
            }
        }

        assert_eq!(
            PASS3_OVERLAP_FALLBACKS.with(|cnt| cnt.get()),
            0,
            "zero Pass 3 overlap fallbacks allowed across all {CASES} seeded cases"
        );
        assert!(
            converged_count >= 100,
            "expected substantial convergence coverage across {CASES} cases, got {converged_count}"
        );
        assert!(
            boundary_past_last_row_cases >= 50,
            "expected substantial visual_active_at_end coverage, got {boundary_past_last_row_cases}"
        );
    }

    #[test]
    fn fenwick_row_occupancy_cache_matches_crossing_cost_at_rows_after_relocations() {
        // Build a wide (>128) segment layout with overlapping and disjoint spans,
        // populate cached rows, relocate segments multiple times, and assert that
        // every queried crossing cost matches `crossing_cost_at_rows` identically.
        let width: usize = 160;
        let window_end: usize = 40;
        let mut segments: Vec<Segment> = Vec::new();
        let mut placed_cols: Vec<Vec<usize>> = vec![Vec::new(); width];

        // Mainline pinned across the whole window on column 0.
        let mut ml = Segment::new(0, 0, window_end);
        ml.pinned = true;
        ml.column = 0;
        segments.push(ml);
        placed_cols[0].push(0);

        // Populate every third column with 2 disjoint segments spanning different rows.
        for col in (1..width).step_by(3) {
            let s1_idx = segments.len();
            let mut s1 = Segment::new(2, 3, 18);
            s1.close_target = Some(20);
            s1.column = col as u32;
            segments.push(s1);
            insert_placed_segment(&mut placed_cols[col], s1_idx, &segments);

            let s2_idx = segments.len();
            let mut s2 = Segment::new(22, 22, 35);
            s2.column = col as u32;
            segments.push(s2);
            insert_placed_segment(&mut placed_cols[col], s2_idx, &segments);
        }

        let probe_rows = [0usize, 2, 3, 10, 18, 20, 22, 30, 35, 40];
        let mut cache = RowOccupancyCache::new(width);
        for &r in &probe_rows {
            cache.ensure_row(
                r,
                &placed_cols,
                &segments,
                |idx| segments[idx].alloc_until(window_end),
                |idx| segments[idx].last_row,
            );
        }
        assert_eq!(cache.len(), probe_rows.len());

        let assert_exact_parity =
            |cache: &RowOccupancyCache, placed_cols: &[Vec<usize>], segments: &[Segment]| {
                for &r1 in &probe_rows {
                    for &r2 in &[3usize, 18, 22, 35] {
                        let anchors = [(12u32, r1), (145u32, r2)];
                        let resolved = [
                            Some((
                                anchors[0].0,
                                cache.anchor_occupancy(
                                    anchors[0].1,
                                    placed_cols,
                                    segments,
                                    |idx| segments[idx].alloc_until(window_end),
                                    |idx| segments[idx].last_row,
                                ),
                            )),
                            Some((
                                anchors[1].0,
                                cache.anchor_occupancy(
                                    anchors[1].1,
                                    placed_cols,
                                    segments,
                                    |idx| segments[idx].alloc_until(window_end),
                                    |idx| segments[idx].last_row,
                                ),
                            )),
                        ];
                        for cand in [0u32, 1, 12, 50, 127, 128, 129, 145, 159] {
                            let cached_cost = crossing_cost_with_occupancy(cand, &resolved, width);
                            let direct_cost = crossing_cost_at_rows(
                                cand,
                                &anchors,
                                placed_cols,
                                segments,
                                |idx| segments[idx].alloc_until(window_end),
                                |idx| segments[idx].last_row,
                            );
                            assert_eq!(
                                cached_cost, direct_cost,
                                "mismatch at cand={cand} anchors={anchors:?}"
                            );
                        }
                    }
                }
            };

        assert_exact_parity(&cache, &placed_cols, &segments);

        // Relocate several segments to empty columns and verify exact parity after each move.
        for move_idx in 0..10usize {
            let seg_idx = 1 + move_idx * 2;
            let old_col = segments[seg_idx].column;
            let new_col = (old_col + 1) % (width as u32);
            assert!(
                !col_overlaps(
                    &placed_cols[new_col as usize],
                    &segments,
                    |idx| segments[idx].alloc_until(window_end),
                    segments[seg_idx].alloc_from,
                    segments[seg_idx].alloc_until(window_end),
                ),
                "target column must be free for test relocation"
            );
            let vis_from = segments[seg_idx].visual_from;
            let vis_end = segments[seg_idx].last_row;
            remove_placed_segment(&mut placed_cols[old_col as usize], seg_idx);
            insert_placed_segment(&mut placed_cols[new_col as usize], seg_idx, &segments);
            segments[seg_idx].column = new_col;
            cache.relocate_segment(vis_from, vis_end, old_col, new_col);
            assert_exact_parity(&cache, &placed_cols, &segments);
        }
    }

    #[test]
    fn row_occupancy_cache_bounds_memory_and_falls_back_to_prefix_sums() {
        let width: usize = 64;
        let window_end: usize = 30;
        let mut segments: Vec<Segment> = Vec::new();
        let mut placed_cols: Vec<Vec<usize>> = vec![Vec::new(); width];
        for (col, col_segs) in placed_cols.iter_mut().enumerate() {
            let idx = segments.len();
            let mut seg = Segment::new(0, col % 5, 25);
            seg.column = col as u32;
            segments.push(seg);
            col_segs.push(idx);
        }

        // Cap at 2 entries: rows beyond the cap must not grow cache len and must
        // fall back to direct prefix sums with identical crossing costs.
        let mut capped = RowOccupancyCache::with_max_entries(width, 2);
        for row in 0..10usize {
            capped.ensure_row(
                row,
                &placed_cols,
                &segments,
                |idx| segments[idx].alloc_until(window_end),
                |idx| segments[idx].last_row,
            );
            assert!(
                capped.len() <= 2,
                "cache exceeded configured cap: {}",
                capped.len()
            );
            let occ = capped.anchor_occupancy(
                row,
                &placed_cols,
                &segments,
                |idx| segments[idx].alloc_until(window_end),
                |idx| segments[idx].last_row,
            );
            let resolved = [Some((50u32, occ))];
            for cand in [1u32, 10, 32, 63] {
                let got = crossing_cost_with_occupancy(cand, &resolved, width);
                let expected = crossing_cost_at_rows(
                    cand,
                    &[(50u32, row)],
                    &placed_cols,
                    &segments,
                    |idx| segments[idx].alloc_until(window_end),
                    |idx| segments[idx].last_row,
                );
                assert_eq!(
                    got, expected,
                    "cap fallback mismatch at row={row} cand={cand}"
                );
            }
        }
    }

    /// Verifies that clock-skewed date-ordered windows passed through
    /// `topo_sort_in_window` satisfy all four `LaneSolver` property invariants:
    /// 1. Every in-window parent edge is drawn (non-dangling, `to_row_offset > 0`,
    ///    landing on the parent commit's exact row).
    /// 2. No two commits or concurrent active lanes share a cell at any row.
    /// 3. The trunk (mainline first-parent chain) stays in lane 0 (`MAINLINE_COLUMN`).
    /// 4. Output is deterministic across repeated runs.
    #[test]
    fn clock_skewed_date_window_through_topo_sort_satisfies_all_four_solver_invariants() {
        use crate::graph::topo_sort_in_window;

        let mut seed: u64 = 0x5EED_C10C_5CE0_1234;
        let mut next_u64 = || {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            seed
        };

        for case in 0..40 {
            let n = 12 + (next_u64() as usize % 24);
            // Build a valid DAG (index 0 = newest, index n-1 = oldest), where
            // index 0..m forms a trunk chain and the rest branch/merge off it.
            let mut dag: Vec<RawCommitNode> = Vec::with_capacity(n);
            for i in 0..n {
                let mut parents = Vec::new();
                if i + 1 < n {
                    parents.push(format!("c{:02}", i + 1));
                    if (next_u64() % 3 == 0) && (i + 2 < n) {
                        let span = n - (i + 2);
                        let p2 = i + 2 + (next_u64() as usize % span);
                        parents.push(format!("c{p2:02}"));
                    }
                }
                dag.push(RawCommitNode {
                    id: format!("c{i:02}"),
                    parent_ids: parents,
                    // Deliberately assign skewed timestamps so shuffling simulates
                    // committer clock skew in Git's default date walk.
                    timestamp: 1_700_000_000 + (next_u64() as i64 % 10_000),
                    author_name: "Skew".to_string(),
                    author_email: "skew@example.com".to_string(),
                    summary: format!("commit c{i:02}"),
                });
            }

            // Simulate clock skew by sorting descending by the skewed timestamp
            // (which places parents above their children).
            let mut skewed = dag.clone();
            skewed.sort_by(|a, b| b.timestamp.cmp(&a.timestamp).then_with(|| a.id.cmp(&b.id)));

            let hint = MainlineHint {
                branch_tips: vec!["c00".to_string()],
                fallback_tip: Some("c00".to_string()),
            };

            let sorted_a = topo_sort_in_window(skewed.clone());
            let sorted_b = topo_sort_in_window(skewed);

            let mut solver_a = LaneSolver::new(12);
            let rows_a = solver_a.solve_with_mainline(sorted_a, &hint);
            let mut solver_b = LaneSolver::new(12);
            let rows_b = solver_b.solve_with_mainline(sorted_b, &hint);

            // Invariant 4: deterministic output.
            assert_eq!(rows_a.len(), n, "case {case}: row count preserved");
            assert_eq!(
                rows_a.len(),
                rows_b.len(),
                "case {case}: deterministic length"
            );
            for (ra, rb) in rows_a.iter().zip(rows_b.iter()) {
                assert_eq!(ra.id, rb.id, "case {case}: deterministic order");
                assert_eq!(ra.lane, rb.lane, "case {case}: deterministic lane");
                assert_eq!(
                    ra.color_index, rb.color_index,
                    "case {case}: deterministic color"
                );
                assert_eq!(
                    ra.connections.len(),
                    rb.connections.len(),
                    "case {case}: deterministic connections"
                );
            }

            let row_by_id: FxHashMap<&str, usize> = rows_a
                .iter()
                .enumerate()
                .map(|(idx, r)| (r.id.as_str(), idx))
                .collect();

            for (idx, row) in rows_a.iter().enumerate() {
                // Invariant 1: every in-window parent edge is drawn (non-dangling)
                // and points strictly downward to the exact parent row.
                assert_eq!(
                    row.parent_ids.len(),
                    row.connections.len(),
                    "case {case} row {idx}: one connection per parent"
                );
                for (parent_id, conn) in row.parent_ids.iter().zip(row.connections.iter()) {
                    if let Some(&target_idx) = row_by_id.get(parent_id.as_str()) {
                        assert!(
                            !conn.is_dangling,
                            "case {case} row {idx} ({}): in-window parent {parent_id} must not be dangling",
                            row.id
                        );
                        assert!(
                            target_idx > idx,
                            "case {case} row {idx}: parent {parent_id} at {target_idx} must be below child"
                        );
                        assert_eq!(
                            idx + conn.to_row_offset as usize,
                            target_idx,
                            "case {case} row {idx}: edge target must match parent row"
                        );
                    }
                }

                // Invariant 2: no duplicate active lanes (no two commits/rails share a cell).
                let mut seen_lanes = std::collections::HashSet::new();
                for &lane in &row.active_lanes {
                    assert!(
                        seen_lanes.insert(lane),
                        "case {case} row {idx}: duplicate active lane {lane}"
                    );
                }

                // Invariant 3: trunk (mainline) stays in lane 0 (MAINLINE_COLUMN).
                if row.is_mainline {
                    assert_eq!(
                        row.lane, MAINLINE_COLUMN,
                        "case {case} row {idx} ({}): mainline must stay in lane 0",
                        row.id
                    );
                }
            }
            assert!(
                rows_a.iter().any(|r| r.is_mainline && r.id == "c00"),
                "case {case}: hinted trunk tip c00 must be on mainline"
            );
        }
    }
}
