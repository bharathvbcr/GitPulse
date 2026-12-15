use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::{BTreeSet, BinaryHeap, HashMap};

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

/// A compact pass-through vertical lane segment across inclusive row bounds
/// `[start_row, end_row]`. Emitted at payload level in place of per-row
/// `active_lanes` / `active_lane_colors` vectors.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LaneSpan {
    pub lane: u32,
    pub color_index: u32,
    pub start_row: u32,
    pub end_row: u32,
}

/// Patch for an earlier page's dangling connection whose parent arrived on a
/// subsequent incremental page.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SeamPatch {
    pub row_index: u32,
    pub connection_index: u32,
    pub to_lane: u32,
    pub to_row_offset: u32,
    pub color_index: u32,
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

/// Output of solving one graph page (or a complete single-page window).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SolvedPage {
    pub rows: Vec<VisualCommitRow>,
    pub lane_spans: Vec<LaneSpan>,
    pub seam_patches: Vec<SeamPatch>,
    pub max_lane: u32,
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

/// Rows between a column's previous occupant ending and its next beginning
/// under which the two still read as one continuous line if painted in the
/// same colour.
const ADJACENT_REUSE_ROWS: usize = 2;

/// An edge emitted as a dangling seam stub on an earlier page that is waiting
/// for its target parent commit to arrive on a later page.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OpenEdge {
    pub row_index: usize,
    pub connection_index: usize,
    pub from_segment: usize,
    pub from_color: u32,
    pub is_merge: bool,
}

/// Open parent reservation held across a page seam.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingParent {
    pub owner_segment: usize,
    pub waiting_edges: Vec<OpenEdge>,
}

/// Segment state carried across page boundaries while the segment still owns
/// a pending parent, has an unresolved closing connector, or is the pinned
/// mainline.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OpenSegment {
    pub column: u32,
    pub color: u32,
    pub pinned: bool,
    pub visual_from: usize,
    pub has_commit: bool,
    pub last_row: usize,
    pub close_target: Option<usize>,
    pub dangling_tail: bool,
    pub open_refs: usize,
}

/// Serializable snapshot of [`IncrementalLaneSolver`] state between pages.
///
/// Size is bounded by O(W) — the number of concurrently active branches at the
/// page seam — rather than total history length N.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SolverCheckpoint {
    pub palette_size: u32,
    pub next_row_offset: usize,
    pub width: u32,
    pub max_lane: u32,
    pub free_columns: BTreeSet<u32>,
    pub busy_columns: Vec<(usize, u32)>,
    pub in_use_colors: Vec<u32>,
    pub color_expiries: Vec<(usize, u32)>,
    pub column_history: Vec<Option<(usize, u32)>>,
    pub color_cursor: usize,
    pub mainline_tail_commit_id: Option<String>,
    pub next_segment_id: usize,
    pub open_segments: HashMap<usize, OpenSegment>,
    pub pending_parents: HashMap<String, PendingParent>,
}

impl SolverCheckpoint {
    /// Approximate heap footprint in bytes for bounded cache eviction.
    pub fn estimated_bytes(&self) -> usize {
        let mut bytes = std::mem::size_of::<Self>();
        bytes += self.free_columns.len() * 16;
        bytes += self.busy_columns.len() * std::mem::size_of::<(usize, u32)>();
        bytes += self.in_use_colors.len() * std::mem::size_of::<u32>();
        bytes += self.color_expiries.len() * std::mem::size_of::<(usize, u32)>();
        bytes += self.column_history.len() * std::mem::size_of::<Option<(usize, u32)>>();
        if let Some(ref tail) = self.mainline_tail_commit_id {
            bytes += tail.capacity();
        }
        bytes += self.open_segments.len() * (std::mem::size_of::<(usize, OpenSegment)>() + 16);
        for (k, v) in &self.pending_parents {
            bytes += k.capacity()
                + std::mem::size_of::<PendingParent>()
                + v.waiting_edges.len() * std::mem::size_of::<OpenEdge>()
                + 32;
        }
        bytes
    }
}

/// Per-page working state for a segment during [`IncrementalLaneSolver`] solving.
struct PageSegment {
    id: usize,
    column: u32,
    color: u32,
    pinned: bool,
    visual_from: usize,
    span_start: usize,
    has_commit_ever: bool,
    touched_this_page: bool,
    last_row: usize,
    close_target: Option<usize>,
    dangling_tail: bool,
    open_refs: usize,
    released: bool,
}

impl PageSegment {
    fn alloc_until(&self) -> usize {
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

/// Stateful streaming lane solver that resolves pages incrementally with
/// online column and color allocation, emitting compact [`LaneSpan`]s and
/// [`SeamPatch`]es across page seams.
pub struct IncrementalLaneSolver {
    palette_size: u32,
    next_row_offset: usize,
    width: u32,
    max_lane: u32,
    free_columns: BTreeSet<u32>,
    busy_columns: BinaryHeap<Reverse<(usize, u32)>>,
    in_use_colors: Vec<u32>,
    color_expiries: BinaryHeap<Reverse<(usize, u32)>>,
    column_history: Vec<Option<(usize, u32)>>,
    color_cursor: usize,
    mainline_tail_commit_id: Option<String>,
    next_segment_id: usize,
    open_segments: HashMap<usize, OpenSegment>,
    pending_parents: HashMap<String, PendingParent>,
}

impl IncrementalLaneSolver {
    pub fn new(palette_size: u32) -> Self {
        let palette = if palette_size > 0 { palette_size } else { 12 };
        Self {
            palette_size: palette,
            next_row_offset: 0,
            width: 0,
            max_lane: 0,
            free_columns: BTreeSet::new(),
            busy_columns: BinaryHeap::new(),
            in_use_colors: vec![0u32; palette as usize],
            color_expiries: BinaryHeap::new(),
            column_history: Vec::new(),
            color_cursor: MAINLINE_COLOR as usize % palette as usize,
            mainline_tail_commit_id: None,
            next_segment_id: 0,
            open_segments: HashMap::new(),
            pending_parents: HashMap::new(),
        }
    }

    pub fn from_checkpoint(cp: SolverCheckpoint) -> Self {
        let palette = if cp.palette_size > 0 {
            cp.palette_size
        } else {
            12
        };
        let mut in_use_colors = cp.in_use_colors;
        in_use_colors.resize(palette as usize, 0);
        let busy_columns = cp.busy_columns.into_iter().map(Reverse).collect();
        let color_expiries = cp.color_expiries.into_iter().map(Reverse).collect();
        Self {
            palette_size: palette,
            next_row_offset: cp.next_row_offset,
            width: cp.width,
            max_lane: cp.max_lane,
            free_columns: cp.free_columns,
            busy_columns,
            in_use_colors,
            color_expiries,
            column_history: cp.column_history,
            color_cursor: cp.color_cursor % palette as usize,
            mainline_tail_commit_id: cp.mainline_tail_commit_id,
            next_segment_id: cp.next_segment_id,
            open_segments: cp.open_segments,
            pending_parents: cp.pending_parents,
        }
    }

    pub fn checkpoint(&self) -> SolverCheckpoint {
        let mut busy_columns: Vec<(usize, u32)> =
            self.busy_columns.iter().map(|Reverse(x)| *x).collect();
        busy_columns.sort_unstable();
        let mut color_expiries: Vec<(usize, u32)> =
            self.color_expiries.iter().map(|Reverse(x)| *x).collect();
        color_expiries.sort_unstable();
        SolverCheckpoint {
            palette_size: self.palette_size,
            next_row_offset: self.next_row_offset,
            width: self.width,
            max_lane: self.max_lane,
            free_columns: self.free_columns.clone(),
            busy_columns,
            in_use_colors: self.in_use_colors.clone(),
            color_expiries,
            column_history: self.column_history.clone(),
            color_cursor: self.color_cursor,
            mainline_tail_commit_id: self.mainline_tail_commit_id.clone(),
            next_segment_id: self.next_segment_id,
            open_segments: self.open_segments.clone(),
            pending_parents: self.pending_parents.clone(),
        }
    }

    pub fn next_row_offset(&self) -> usize {
        self.next_row_offset
    }

    fn expire_before(&mut self, row: usize) {
        while let Some(&Reverse((until, column))) = self.busy_columns.peek() {
            if until < row {
                self.busy_columns.pop();
                self.free_columns.insert(column);
            } else {
                break;
            }
        }
        while let Some(&Reverse((until, color))) = self.color_expiries.peek() {
            if until < row {
                self.color_expiries.pop();
                if let Some(slot) = self.in_use_colors.get_mut(color as usize) {
                    *slot = slot.saturating_sub(1);
                }
            } else {
                break;
            }
        }
    }

    fn allocate_column_and_color(&mut self, alloc_from: usize) -> (usize, u32, u32) {
        self.expire_before(alloc_from);
        let column = match self.free_columns.iter().next().copied() {
            Some(c) => {
                self.free_columns.remove(&c);
                c
            }
            None => {
                let c = self.width;
                self.width += 1;
                self.column_history.push(None);
                c
            }
        };

        let palette = self.palette_size as usize;
        let avoid = self
            .column_history
            .get(column as usize)
            .copied()
            .flatten()
            .and_then(|(until, color)| {
                (alloc_from <= until.saturating_add(ADJACENT_REUSE_ROWS)).then_some(color)
            });

        let mut chosen = (self.color_cursor % palette) as u32;
        let mut found = false;
        for step in 0..palette {
            let candidate = (self.color_cursor + step) % palette;
            if self.in_use_colors[candidate] == 0 && avoid != Some(candidate as u32) {
                chosen = candidate as u32;
                found = true;
                break;
            }
        }
        if !found {
            for step in 0..palette {
                let candidate = (self.color_cursor + step) % palette;
                if self.in_use_colors[candidate] == 0 {
                    chosen = candidate as u32;
                    break;
                }
            }
        }

        self.color_cursor = (chosen as usize + 1) % palette;
        self.in_use_colors[chosen as usize] += 1;
        let seg_id = self.next_segment_id;
        self.next_segment_id += 1;
        (seg_id, column, chosen)
    }

    fn schedule_release(&mut self, column: u32, color: u32, until: usize) {
        self.busy_columns.push(Reverse((until, column)));
        self.color_expiries.push(Reverse((until, color)));
        if let Some(slot) = self.column_history.get_mut(column as usize) {
            *slot = Some((until, color));
        }
    }

    /// Solves the initial page (`skip == 0`) with the given [`MainlineHint`].
    /// When `has_more` is true, out-of-page parents are preserved in the
    /// checkpoint so subsequent calls to [`Self::solve_next_page`] can stitch
    /// seams without re-solving earlier rows.
    pub fn solve_first_page(
        &mut self,
        commits: &[RawCommitNode],
        hint: &MainlineHint,
        has_more: bool,
    ) -> SolvedPage {
        self.solve_page_internal(commits, Some(hint), has_more)
    }

    /// Solves a continuation page (`skip > 0`) from the solver's current state.
    pub fn solve_next_page(&mut self, commits: &[RawCommitNode], has_more: bool) -> SolvedPage {
        self.solve_page_internal(commits, None, has_more)
    }

    fn solve_page_internal(
        &mut self,
        commits: &[RawCommitNode],
        first_page_hint: Option<&MainlineHint>,
        has_more: bool,
    ) -> SolvedPage {
        let n = commits.len();
        if n == 0 {
            return SolvedPage {
                rows: Vec::new(),
                lane_spans: Vec::new(),
                seam_patches: Vec::new(),
                max_lane: self.max_lane,
            };
        }

        let base_row = self.next_row_offset;

        // First occurrence wins: a later duplicate id is corrupt input and
        // must not steal endpoints from the earlier row.
        let mut row_of: HashMap<&str, usize> = HashMap::with_capacity(n);
        for (idx, commit) in commits.iter().enumerate() {
            if commit.id.is_empty() {
                continue;
            }
            row_of.entry(commit.id.as_str()).or_insert(idx);
        }

        // Load carried-over open segments into a dense page-local vector for
        // O(1) indexing during the row walk.
        let mut segs: Vec<PageSegment> = Vec::with_capacity(self.open_segments.len() + 64);
        let mut id_to_local: HashMap<usize, usize> =
            HashMap::with_capacity(self.open_segments.len() + 64);
        let mut open_keys: Vec<usize> = self.open_segments.keys().copied().collect();
        open_keys.sort_unstable();
        for seg_id in open_keys {
            if let Some(open) = self.open_segments.remove(&seg_id) {
                let span_start = if open.has_commit {
                    open.last_row.saturating_add(1)
                } else {
                    open.visual_from
                };
                let local_idx = segs.len();
                segs.push(PageSegment {
                    id: seg_id,
                    column: open.column,
                    color: open.color,
                    pinned: open.pinned,
                    visual_from: open.visual_from,
                    span_start,
                    has_commit_ever: open.has_commit,
                    touched_this_page: false,
                    last_row: open.last_row,
                    close_target: open.close_target,
                    dangling_tail: open.dangling_tail,
                    open_refs: open.open_refs,
                    released: false,
                });
                id_to_local.insert(seg_id, local_idx);
            }
        }

        // In-page parent ownership map (zero String allocations for in-page edges).
        let mut in_page_owner: HashMap<&str, usize> = HashMap::new();

        // ---- Pass 0: reserve / continue the mainline. --------------------
        if let Some(hint) = first_page_hint {
            let chain = mainline_chain(commits, &row_of, hint);
            let tip = chain[0];
            let mainline_color = MAINLINE_COLOR % self.palette_size;
            let local_idx = segs.len();
            segs.push(PageSegment {
                id: MAINLINE_SEGMENT,
                column: MAINLINE_COLUMN,
                color: mainline_color,
                pinned: true,
                visual_from: base_row + tip,
                span_start: base_row + tip,
                has_commit_ever: false,
                touched_this_page: false,
                last_row: base_row + tip,
                close_target: None,
                dangling_tail: false,
                open_refs: 0,
                released: false,
            });
            id_to_local.insert(MAINLINE_SEGMENT, local_idx);
            self.width = self.width.max(MAINLINE_COLUMN + 1);
            if self.column_history.len() < self.width as usize {
                self.column_history.resize(self.width as usize, None);
            }
            self.in_use_colors[mainline_color as usize] += 1;
            self.color_cursor = (mainline_color as usize + 1) % self.palette_size as usize;
            self.next_segment_id = self.next_segment_id.max(MAINLINE_SEGMENT + 1);

            for &row in &chain {
                in_page_owner.insert(commits[row].id.as_str(), local_idx);
            }

            // Record the mainline tail parent if the chain leaves page 0.
            self.mainline_tail_commit_id = None;
            if has_more {
                if let Some(&last_local) = chain.last() {
                    if let Some(p0) = commits[last_local].parent_ids.first() {
                        if !p0.is_empty() && !row_of.contains_key(p0.as_str()) {
                            self.mainline_tail_commit_id = Some(p0.clone());
                        }
                    }
                }
            }
        } else if let Some(tail_id) = self.mainline_tail_commit_id.clone() {
            if let Some(&local_tip) = row_of.get(tail_id.as_str()) {
                let mainline_local = id_to_local[&MAINLINE_SEGMENT];
                let chain = first_parent_chain(commits, &row_of, local_tip);
                for &row in &chain {
                    let cid = commits[row].id.as_str();
                    if let Some(pp) = self.pending_parents.get_mut(cid) {
                        if pp.owner_segment != MAINLINE_SEGMENT {
                            // Reclaim this mainline ancestor from an earlier-page
                            // side branch that reached it before mainline did.
                            let old_owner_id = pp.owner_segment;
                            pp.owner_segment = MAINLINE_SEGMENT;
                            segs[mainline_local].open_refs += 1;
                            if let Some(&old_local) = id_to_local.get(&old_owner_id) {
                                // Any first-parent waiting edge from old_owner_id
                                // now becomes a closing edge into MAINLINE_SEGMENT,
                                // which holds one open_ref until `cid` is visited.
                                let closing_edges = pp
                                    .waiting_edges
                                    .iter()
                                    .filter(|e| !e.is_merge && e.from_segment == old_owner_id)
                                    .count();
                                // Lose the 1 ownership ref, gain `closing_edges` closing refs.
                                segs[old_local].open_refs =
                                    segs[old_local].open_refs.saturating_sub(1) + closing_edges;
                                if !segs[old_local].pinned
                                    && segs[old_local].open_refs == 0
                                    && !segs[old_local].released
                                {
                                    let until = if segs[old_local].has_commit_ever {
                                        segs[old_local].alloc_until()
                                    } else {
                                        base_row.saturating_sub(1)
                                    };
                                    let col = segs[old_local].column;
                                    let clr = segs[old_local].color;
                                    segs[old_local].released = true;
                                    self.schedule_release(col, clr, until);
                                }
                            }
                        }
                    } else {
                        in_page_owner.insert(cid, mainline_local);
                    }
                }
                self.mainline_tail_commit_id = None;
                if has_more {
                    if let Some(&last_local) = chain.last() {
                        if let Some(p0) = commits[last_local].parent_ids.first() {
                            if !p0.is_empty() && !row_of.contains_key(p0.as_str()) {
                                self.mainline_tail_commit_id = Some(p0.clone());
                            }
                        }
                    }
                }
            }
        }

        // ---- Pass 1+2 (online): walk commits, allocate columns/colors, emit rows. ----
        let mut visual_rows = Vec::with_capacity(n);
        let mut seam_patches: Vec<SeamPatch> = Vec::new();
        let mut page_max_lane = self.max_lane;

        for (i, commit) in commits.iter().enumerate() {
            let g = base_row + i;
            self.expire_before(g);

            let seg_local = if let Some(pp) = self.pending_parents.remove(commit.id.as_str()) {
                let owner_local = id_to_local[&pp.owner_segment];
                let owner_col = segs[owner_local].column;
                let owner_color = segs[owner_local].color;
                segs[owner_local].open_refs = segs[owner_local].open_refs.saturating_sub(1);

                for edge in pp.waiting_edges {
                    let patch_color = if edge.is_merge {
                        owner_color
                    } else {
                        edge.from_color
                    };
                    seam_patches.push(SeamPatch {
                        row_index: edge.row_index as u32,
                        connection_index: edge.connection_index as u32,
                        to_lane: owner_col,
                        to_row_offset: (g - edge.row_index) as u32,
                        color_index: patch_color,
                        is_dangling: false,
                    });
                    page_max_lane = page_max_lane.max(owner_col);

                    if !edge.is_merge && edge.from_segment != pp.owner_segment {
                        if let Some(&from_local) = id_to_local.get(&edge.from_segment) {
                            let from_seg = &mut segs[from_local];
                            from_seg.close_target =
                                Some(from_seg.close_target.map_or(g, |e| e.max(g)));
                            from_seg.open_refs = from_seg.open_refs.saturating_sub(1);
                            if !from_seg.pinned && from_seg.open_refs == 0 && !from_seg.released {
                                let until = from_seg.alloc_until();
                                let col = from_seg.column;
                                let clr = from_seg.color;
                                from_seg.released = true;
                                self.schedule_release(col, clr, until);
                            }
                        }
                    }
                }
                owner_local
            } else if let Some(local_idx) = in_page_owner.remove(commit.id.as_str()) {
                local_idx
            } else {
                let (seg_id, column, color) = self.allocate_column_and_color(g);
                let local_idx = segs.len();
                segs.push(PageSegment {
                    id: seg_id,
                    column,
                    color,
                    pinned: false,
                    visual_from: g,
                    span_start: g,
                    has_commit_ever: false,
                    touched_this_page: false,
                    last_row: g,
                    close_target: None,
                    dangling_tail: false,
                    open_refs: 0,
                    released: false,
                });
                id_to_local.insert(seg_id, local_idx);
                local_idx
            };

            segs[seg_local].last_row = g;
            segs[seg_local].has_commit_ever = true;
            segs[seg_local].touched_this_page = true;

            let seg_id = segs[seg_local].id;
            let lane = segs[seg_local].column;
            let color = segs[seg_local].color;
            page_max_lane = page_max_lane.max(lane);

            let mut continues_below = false;
            let mut has_in_page_continuation = false;
            let mut has_dangling_dead = false;
            let mut connections = Vec::with_capacity(commit.parent_ids.len());

            for (k, parent_id) in commit.parent_ids.iter().enumerate() {
                if parent_id.is_empty() {
                    connections.push(LaneConnection {
                        from_lane: lane,
                        to_lane: lane,
                        to_row_offset: 1,
                        is_merge: k > 0,
                        color_index: color,
                        is_dangling: true,
                    });
                    has_dangling_dead = true;
                    continue;
                }

                if let Some(&parent_local_row) = row_of.get(parent_id.as_str()) {
                    if parent_local_row <= i {
                        // Malformed / cyclic parent at or above current row.
                        connections.push(LaneConnection {
                            from_lane: lane,
                            to_lane: lane,
                            to_row_offset: 1,
                            is_merge: k > 0,
                            color_index: color,
                            is_dangling: true,
                        });
                        has_dangling_dead = true;
                        continue;
                    }

                    let parent_global_row = base_row + parent_local_row;
                    let existing_owner =
                        in_page_owner.get(parent_id.as_str()).copied().or_else(|| {
                            self.pending_parents
                                .get(parent_id.as_str())
                                .map(|pp| id_to_local[&pp.owner_segment])
                        });

                    if k == 0 {
                        match existing_owner {
                            Some(owner_local) if owner_local != seg_local => {
                                let owner_col = segs[owner_local].column;
                                segs[seg_local].close_target = Some(
                                    segs[seg_local]
                                        .close_target
                                        .map_or(parent_global_row, |e| e.max(parent_global_row)),
                                );
                                connections.push(LaneConnection {
                                    from_lane: lane,
                                    to_lane: owner_col,
                                    to_row_offset: (parent_local_row - i) as u32,
                                    is_merge: false,
                                    color_index: color,
                                    is_dangling: false,
                                });
                                page_max_lane = page_max_lane.max(owner_col);
                            }
                            Some(_) => {
                                connections.push(LaneConnection {
                                    from_lane: lane,
                                    to_lane: lane,
                                    to_row_offset: (parent_local_row - i) as u32,
                                    is_merge: false,
                                    color_index: color,
                                    is_dangling: false,
                                });
                                has_in_page_continuation = true;
                            }
                            None => {
                                in_page_owner.insert(parent_id.as_str(), seg_local);
                                connections.push(LaneConnection {
                                    from_lane: lane,
                                    to_lane: lane,
                                    to_row_offset: (parent_local_row - i) as u32,
                                    is_merge: false,
                                    color_index: color,
                                    is_dangling: false,
                                });
                                has_in_page_continuation = true;
                            }
                        }
                        continues_below = true;
                    } else if let Some(owner_local) = existing_owner {
                        let owner_col = segs[owner_local].column;
                        let owner_color = segs[owner_local].color;
                        connections.push(LaneConnection {
                            from_lane: lane,
                            to_lane: owner_col,
                            to_row_offset: (parent_local_row - i) as u32,
                            is_merge: true,
                            color_index: owner_color,
                            is_dangling: false,
                        });
                        page_max_lane = page_max_lane.max(owner_col);
                    } else if !continues_below && seg_id != MAINLINE_SEGMENT {
                        in_page_owner.insert(parent_id.as_str(), seg_local);
                        connections.push(LaneConnection {
                            from_lane: lane,
                            to_lane: lane,
                            to_row_offset: (parent_local_row - i) as u32,
                            is_merge: true,
                            color_index: color,
                            is_dangling: false,
                        });
                        continues_below = true;
                        has_in_page_continuation = true;
                    } else {
                        let (spawned_id, spawned_col, spawned_color) =
                            self.allocate_column_and_color(g);
                        let spawned_local = segs.len();
                        segs.push(PageSegment {
                            id: spawned_id,
                            column: spawned_col,
                            color: spawned_color,
                            pinned: false,
                            visual_from: g + 1,
                            span_start: g + 1,
                            has_commit_ever: false,
                            touched_this_page: false,
                            last_row: parent_global_row,
                            close_target: None,
                            dangling_tail: false,
                            open_refs: 0,
                            released: false,
                        });
                        id_to_local.insert(spawned_id, spawned_local);
                        in_page_owner.insert(parent_id.as_str(), spawned_local);
                        connections.push(LaneConnection {
                            from_lane: lane,
                            to_lane: spawned_col,
                            to_row_offset: (parent_local_row - i) as u32,
                            is_merge: true,
                            color_index: spawned_color,
                            is_dangling: false,
                        });
                        page_max_lane = page_max_lane.max(spawned_col);
                    }
                    continue;
                }

                // Parent is NOT in this page.
                connections.push(LaneConnection {
                    from_lane: lane,
                    to_lane: lane,
                    to_row_offset: 1,
                    is_merge: k > 0,
                    color_index: color,
                    is_dangling: true,
                });

                if !has_more {
                    has_dangling_dead = true;
                    continue;
                }

                // Cross-page parent: preserve open reservation for future pages.
                let edge = OpenEdge {
                    row_index: g,
                    connection_index: k,
                    from_segment: seg_id,
                    from_color: color,
                    is_merge: k > 0,
                };
                if k == 0 {
                    if let Some(pp) = self.pending_parents.get_mut(parent_id.as_str()) {
                        if pp.owner_segment != seg_id {
                            segs[seg_local].open_refs += 1;
                        }
                        pp.waiting_edges.push(edge);
                    } else {
                        segs[seg_local].open_refs += 1;
                        self.pending_parents.insert(
                            parent_id.clone(),
                            PendingParent {
                                owner_segment: seg_id,
                                waiting_edges: vec![edge],
                            },
                        );
                    }
                    continues_below = true;
                } else if let Some(pp) = self.pending_parents.get_mut(parent_id.as_str()) {
                    pp.waiting_edges.push(edge);
                } else if !continues_below && seg_id != MAINLINE_SEGMENT {
                    segs[seg_local].open_refs += 1;
                    self.pending_parents.insert(
                        parent_id.clone(),
                        PendingParent {
                            owner_segment: seg_id,
                            waiting_edges: vec![edge],
                        },
                    );
                    continues_below = true;
                } else {
                    let (spawned_id, spawned_col, spawned_color) =
                        self.allocate_column_and_color(g);
                    let spawned_local = segs.len();
                    segs.push(PageSegment {
                        id: spawned_id,
                        column: spawned_col,
                        color: spawned_color,
                        pinned: false,
                        visual_from: g + 1,
                        span_start: g + 1,
                        has_commit_ever: false,
                        touched_this_page: false,
                        last_row: g,
                        close_target: None,
                        dangling_tail: false,
                        open_refs: 1,
                        released: false,
                    });
                    id_to_local.insert(spawned_id, spawned_local);
                    self.pending_parents.insert(
                        parent_id.clone(),
                        PendingParent {
                            owner_segment: spawned_id,
                            waiting_edges: vec![edge],
                        },
                    );
                }
            }

            // If this segment does not continue (in-page or cross-page) and is
            // not pinned, schedule its column and color for release.
            if !segs[seg_local].pinned
                && !has_in_page_continuation
                && segs[seg_local].open_refs == 0
                && !segs[seg_local].released
            {
                if has_dangling_dead {
                    segs[seg_local].dangling_tail = true;
                }
                let until = segs[seg_local].alloc_until();
                segs[seg_local].released = true;
                self.schedule_release(lane, color, until);
            }

            visual_rows.push(VisualCommitRow {
                id: commit.id.clone(),
                parent_ids: commit.parent_ids.clone(),
                summary: commit.summary.clone(),
                author_name: commit.author_name.clone(),
                author_email: commit.author_email.clone(),
                timestamp: commit.timestamp,
                lane,
                color_index: color,
                connections,
                is_merge: commit.parent_ids.len() > 1,
                is_root: commit.parent_ids.is_empty(),
                is_mainline: seg_id == MAINLINE_SEGMENT,
            });
        }

        // ---- Pass 3: emit compact LaneSpans directly from segment bounds. ----
        let mut lane_spans = Vec::new();
        for seg in segs {
            if seg.touched_this_page && seg.span_start <= seg.last_row {
                page_max_lane = page_max_lane.max(seg.column);
                lane_spans.push(LaneSpan {
                    lane: seg.column,
                    color_index: seg.color,
                    start_row: seg.span_start as u32,
                    end_row: seg.last_row as u32,
                });
            }
            if seg.pinned || seg.open_refs > 0 {
                self.open_segments.insert(
                    seg.id,
                    OpenSegment {
                        column: seg.column,
                        color: seg.color,
                        pinned: seg.pinned,
                        visual_from: seg.visual_from,
                        has_commit: seg.has_commit_ever,
                        last_row: seg.last_row,
                        close_target: seg.close_target,
                        dangling_tail: seg.dangling_tail,
                        open_refs: seg.open_refs,
                    },
                );
            }
        }

        self.next_row_offset = base_row + n;
        self.max_lane = page_max_lane;

        SolvedPage {
            rows: visual_rows,
            lane_spans,
            seam_patches,
            max_lane: page_max_lane,
        }
    }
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
        self.solve_page_with_mainline(commits, &MainlineHint::default())
            .rows
    }

    /// Solves the visual DAG layout for a topologically sorted list of
    /// commits, keeping the branch described by `hint` straight on column 0.
    pub fn solve_with_mainline(
        &mut self,
        commits: &[RawCommitNode],
        hint: &MainlineHint,
    ) -> Vec<VisualCommitRow> {
        self.solve_page_with_mainline(commits, hint).rows
    }

    /// Solves a single-page graph window and returns rows together with
    /// compact [`LaneSpan`]s and `max_lane`.
    pub fn solve_page_with_mainline(
        &mut self,
        commits: &[RawCommitNode],
        hint: &MainlineHint,
    ) -> SolvedPage {
        let mut inc = IncrementalLaneSolver::new(self.palette_size);
        inc.solve_first_page(commits, hint, false)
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
                std::iter::once(r.lane).chain(
                    r.connections
                        .iter()
                        .filter(|c| !c.is_dangling)
                        .map(|c| c.to_lane),
                )
            })
            .max()
            .unwrap_or(0)
    }

    fn active_lanes_at(spans: &[LaneSpan], row: usize) -> Vec<u32> {
        let r = row as u32;
        let mut lanes: Vec<u32> = spans
            .iter()
            .filter(|s| s.start_row <= r && r <= s.end_row)
            .map(|s| s.lane)
            .collect();
        lanes.sort_unstable();
        lanes.dedup();
        lanes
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
        let solved = solver.solve_page_with_mainline(&commits, &MainlineHint::default());
        let max_lane = solved.max_lane;
        let max_live = (0..solved.rows.len())
            .map(|i| active_lanes_at(&solved.lane_spans, i).len() as u32)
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
        let solved = LaneSolver::new(12).solve_page_with_mainline(&commits, &hint(&["m2"], None));
        let rows = &solved.rows;
        assert_eq!(mainline_ids(rows), vec!["m2", "m1"]);
        assert_eq!(lane_of(rows, "m2"), 0);
        assert_eq!(lane_of(rows, "f2"), 1);
        assert_eq!(lane_of(rows, "f1"), 1);
        for i in 0..2 {
            assert!(
                !active_lanes_at(&solved.lane_spans, i).contains(&MAINLINE_COLUMN),
                "column 0 must stay empty above the mainline tip, row {} shows it",
                rows[i].id
            );
        }
        assert!(active_lanes_at(&solved.lane_spans, 2).contains(&MAINLINE_COLUMN));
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
        let solved =
            LaneSolver::new(12).solve_page_with_mainline(&commits, &MainlineHint::default());
        let rows = &solved.rows;
        assert_eq!(mainline_ids(rows), vec!["m2", "m1"]);
        for (idx, row) in rows.iter().enumerate().skip(2) {
            assert_ne!(
                row.lane, MAINLINE_COLUMN,
                "{} was drawn on main's column",
                row.id
            );
            assert!(!active_lanes_at(&solved.lane_spans, idx).contains(&MAINLINE_COLUMN));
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

    fn apply_seam_patches(rows: &mut [VisualCommitRow], patches: &[SeamPatch]) {
        for p in patches {
            let conn = &mut rows[p.row_index as usize].connections[p.connection_index as usize];
            conn.to_lane = p.to_lane;
            conn.to_row_offset = p.to_row_offset;
            conn.color_index = p.color_index;
            conn.is_dangling = p.is_dangling;
        }
    }

    fn assert_graph_invariants(
        commits: &[RawCommitNode],
        rows: &[VisualCommitRow],
        spans: &[LaneSpan],
        hint: &MainlineHint,
    ) {
        assert_eq!(commits.len(), rows.len());
        let row_of: HashMap<&str, usize> = commits
            .iter()
            .enumerate()
            .map(|(i, c)| (c.id.as_str(), i))
            .collect();

        // Invariant 1: Every in-window parent edge is drawn and lands on the parent's lane.
        for (i, (commit, row)) in commits.iter().zip(rows.iter()).enumerate() {
            assert_eq!(row.connections.len(), commit.parent_ids.len());
            for (k, pid) in commit.parent_ids.iter().enumerate() {
                let conn = &row.connections[k];
                if let Some(&parent_row) = row_of.get(pid.as_str()).filter(|&&r| r > i) {
                    assert!(
                        !conn.is_dangling,
                        "row {i} ({}) parent {k} ({pid}) at row {parent_row} remained dangling",
                        commit.id
                    );
                    assert_eq!(conn.to_row_offset as usize, parent_row - i);
                    assert_eq!(conn.to_lane, rows[parent_row].lane);
                } else {
                    assert!(conn.is_dangling);
                }
            }
        }

        // Invariant 2: No two nodes share a (row, lane) cell — guaranteed by one node per row —
        // and no two lane spans on the same lane overlap in rows with different colors.
        let mut by_lane: HashMap<u32, Vec<(u32, u32)>> = HashMap::new();
        for s in spans {
            assert!(s.start_row <= s.end_row);
            by_lane
                .entry(s.lane)
                .or_default()
                .push((s.start_row, s.end_row));
        }
        for (lane, mut intervals) in by_lane {
            intervals.sort_unstable();
            for win in intervals.windows(2) {
                assert!(
                    win[0].1 < win[1].0,
                    "overlapping spans on lane {lane}: {:?} vs {:?}",
                    win[0],
                    win[1]
                );
            }
        }

        // Invariant 3: Trunk (mainline) stays in lane 0 across all pages.
        let expected_mainline: HashSet<String> =
            mainline_chain_ids(commits, hint).into_iter().collect();
        for row in rows {
            if expected_mainline.contains(&row.id) {
                assert!(row.is_mainline, "{} should be mainline", row.id);
                assert_eq!(row.lane, MAINLINE_COLUMN, "{} left lane 0", row.id);
                assert_eq!(row.color_index, MAINLINE_COLOR);
            } else {
                assert_ne!(
                    row.lane, MAINLINE_COLUMN,
                    "non-mainline {} on lane 0",
                    row.id
                );
            }
        }
    }

    #[test]
    fn test_incremental_paged_solve_matches_invariants_and_determinism() {
        // Multi-branch tangled history with merges, criss-cross, octopus, orphan root, shallow boundary.
        let commits = vec![
            make_commit("m5", vec!["m4", "f3", "g2"]),
            make_commit("f3", vec!["f2"]),
            make_commit("g2", vec!["g1"]),
            make_commit("m4", vec!["m3"]),
            make_commit("f2", vec!["f1", "g1"]),
            make_commit("g1", vec!["f1", "m2"]),
            make_commit("m3", vec!["m2"]),
            make_commit("f1", vec!["m1"]),
            make_commit("orphan", vec![]),
            make_commit("m2", vec!["m1"]),
            make_commit("shallow", vec![UNKNOWN_PARENT]),
            make_commit("m1", vec!["m0"]),
            make_commit("m0", vec![]),
        ];
        let h = hint(&["m5"], None);

        // Single-page reference solve.
        let single = LaneSolver::new(12).solve_page_with_mainline(&commits, &h);
        assert_graph_invariants(&commits, &single.rows, &single.lane_spans, &h);

        // Multi-page solve across every split size 1..=commits.len() with checkpoint serialization round-trip.
        for page_size in [1usize, 2, 3, 4, 5, 7, 13] {
            let mut inc = IncrementalLaneSolver::new(12);
            let mut all_rows = Vec::new();
            let mut all_spans = Vec::new();
            let mut offset = 0;
            let mut first = true;
            while offset < commits.len() {
                let end = (offset + page_size).min(commits.len());
                let has_more = end < commits.len();
                let page = if first {
                    first = false;
                    inc.solve_first_page(&commits[offset..end], &h, has_more)
                } else {
                    // Round-trip checkpoint through serde_json to verify serializability.
                    let cp_json = serde_json::to_vec(&inc.checkpoint()).expect("serialize cp");
                    let cp: SolverCheckpoint =
                        serde_json::from_slice(&cp_json).expect("deserialize cp");
                    inc = IncrementalLaneSolver::from_checkpoint(cp);
                    inc.solve_next_page(&commits[offset..end], has_more)
                };
                apply_seam_patches(&mut all_rows, &page.seam_patches);
                all_rows.extend(page.rows);
                all_spans.extend(page.lane_spans);
                offset = end;
            }
            assert_graph_invariants(&commits, &all_rows, &all_spans, &h);

            // Invariant 4: Determinism — running the same paged sequence again produces identical output.
            let mut inc2 = IncrementalLaneSolver::new(12);
            let mut all_rows2 = Vec::new();
            let mut all_spans2 = Vec::new();
            let mut offset2 = 0;
            let mut first2 = true;
            while offset2 < commits.len() {
                let end = (offset2 + page_size).min(commits.len());
                let has_more = end < commits.len();
                let page = if first2 {
                    first2 = false;
                    inc2.solve_first_page(&commits[offset2..end], &h, has_more)
                } else {
                    inc2.solve_next_page(&commits[offset2..end], has_more)
                };
                apply_seam_patches(&mut all_rows2, &page.seam_patches);
                all_rows2.extend(page.rows);
                all_spans2.extend(page.lane_spans);
                offset2 = end;
            }
            assert_eq!(all_rows, all_rows2);
            assert_eq!(all_spans, all_spans2);
        }
    }

    #[test]
    fn test_mainline_reclamation_across_page_seam() {
        // Page 0: feature f1 points directly to m0 (which is on page 1), while
        // mainline m2 points to m1 (also on page 1). On page 0, f1 optimistically
        // reserves m0. On page 1, mainline continues m2 -> m1 -> m0 and MUST
        // reclaim m0 so m0 stays on column 0 and f1 closes into column 0.
        let commits = vec![
            make_commit("f2", vec!["f1"]),
            make_commit("m2", vec!["m1"]),
            make_commit("f1", vec!["m0"]),
            // --- page seam ---
            make_commit("m1", vec!["m0"]),
            make_commit("m0", vec![]),
        ];
        let h = hint(&["m2"], None);
        let mut inc = IncrementalLaneSolver::new(12);
        let p0 = inc.solve_first_page(&commits[..3], &h, true);
        let p1 = inc.solve_next_page(&commits[3..], false);

        let mut rows = p0.rows;
        apply_seam_patches(&mut rows, &p1.seam_patches);
        rows.extend(p1.rows);
        let mut spans = p0.lane_spans;
        spans.extend(p1.lane_spans);

        assert_graph_invariants(&commits, &rows, &spans, &h);
        assert_eq!(lane_of(&rows, "m2"), 0);
        assert_eq!(lane_of(&rows, "m1"), 0);
        assert_eq!(lane_of(&rows, "m0"), 0);
        assert_eq!(lane_of(&rows, "f1"), 1);
        assert_eq!(rows[2].connections[0].to_lane, 0);
        assert_eq!(rows[2].connections[0].to_row_offset, 2);
        assert!(!rows[2].connections[0].is_dangling);
    }
}
