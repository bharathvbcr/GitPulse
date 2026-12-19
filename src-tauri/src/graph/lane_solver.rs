use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap};
use std::ops::Bound::Excluded;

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
    /// Present when this row is a coarsened supernode representing multiple
    /// collapsed commits. Omitted when `None` so uncoarsened rows stay
    /// byte-for-byte compatible with older payloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supernode: Option<super::SupernodeMetadata>,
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
    pub fn solve(&mut self, commits: Vec<RawCommitNode>) -> Vec<VisualCommitRow> {
        self.solve_with_mainline(commits, &MainlineHint::default())
    }

    /// Solves the visual DAG layout for a topologically sorted list of
    /// commits, keeping the branch described by `hint` straight on column 0.
    ///
    /// Consumes `commits` by value so commit string buffers (`id`, `parent_ids`,
    /// `summary`, `author_name`, `author_email`) move directly into the output
    /// [`VisualCommitRow`]s with zero clones.
    pub fn solve_with_mainline(
        &mut self,
        commits: Vec<RawCommitNode>,
        hint: &MainlineHint,
    ) -> Vec<VisualCommitRow> {
        self.solve_with_hints(commits, hint, &HashMap::new())
    }

    /// Solves the visual DAG layout for a topologically sorted list of
    /// commits, keeping the branch described by `hint` straight on column 0
    /// and preserving prior columns and colors from `lane_hints` for surviving
    /// segments whenever free and consistent with mainline pinning.
    ///
    /// Consumes `commits` by value so commit string buffers (`id`, `parent_ids`,
    /// `summary`, `author_name`, `author_email`) move directly into the output
    /// [`VisualCommitRow`]s with zero clones.
    pub fn solve_with_hints(
        &mut self,
        commits: Vec<RawCommitNode>,
        hint: &MainlineHint,
        lane_hints: &HashMap<String, LaneHint>,
    ) -> Vec<VisualCommitRow> {
        const NO_SEG: usize = usize::MAX;
        let n = commits.len();
        if n == 0 {
            return Vec::new();
        }
        let window_end = n - 1;

        let mut segments: Vec<Segment> = Vec::new();
        let mut seg_of_row: Vec<usize> = vec![0; n];
        let mut conn_specs_flat: Vec<ConnSpec> = Vec::with_capacity(n);
        let mut conn_starts: Vec<u32> = Vec::with_capacity(n + 1);
        conn_starts.push(0);

        // Borrow `&str` slices from `commits` strictly within Pass 0 and Pass 1
        // so `row_of` drops before Pass 3 moves strings out of `commits`.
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

            // ---- Pass 0: reserve the mainline. ------------------------------
            // Every commit on the pinned chain is claimed for segment 0 before
            // any row is walked, so no feature chain reaching a main ancestor
            // first in row order can take ownership of it.
            //
            // `pending[row]` stores the segment that reserved `row`, or `NO_SEG`
            // if unreserved. Every reservation targets an in-window first-occurrence
            // row strictly below the reserving row (or on the mainline chain), so
            // flat row indexing is O(1) with zero hashing and zero rehashes.
            let mut pending: Vec<usize> = vec![NO_SEG; n];
            let mut pending_count: usize = 0;
            {
                let chain = mainline_chain(&commits, &row_of, hint);
                let tip = chain[0];
                let mut mainline = Segment::new(0, tip, tip);
                mainline.pinned = true;
                segments.push(mainline);
                debug_assert_eq!(segments.len() - 1, MAINLINE_SEGMENT);
                for &row in &chain {
                    if pending[row] == NO_SEG {
                        pending_count += 1;
                    }
                    pending[row] = MAINLINE_SEGMENT;
                }
            }

            // ---- Pass 1: build segments and flattened connection specs. -----
            for (i, commit) in commits.iter().enumerate() {
                let seg_id = if pending[i] != NO_SEG {
                    let seg = pending[i];
                    pending[i] = NO_SEG;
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
                        let existing_owner = pending[parent_row];
                        if existing_owner != NO_SEG && existing_owner != seg_id {
                            // Another segment already reserved this parent:
                            // this chain ends here and its connector descends
                            // to the owner's row, keeping the column busy
                            // until then.
                            conn_specs_flat.push(ConnSpec::Edge {
                                segment: existing_owner,
                                target_row: parent_row,
                            });
                            let seg = &mut segments[seg_id];
                            seg.close_target =
                                Some(seg.close_target.map_or(parent_row, |existing: usize| {
                                    existing.max(parent_row)
                                }));
                            if seg.close_into.is_none() {
                                seg.close_into = Some(existing_owner);
                            }
                        } else if existing_owner != NO_SEG {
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
                    } else if pending[parent_row] != NO_SEG {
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
                conn_starts.push(conn_specs_flat.len() as u32);
            }
            debug_assert_eq!(
                pending_count, 0,
                "every reservation targets an in-window row and must be consumed"
            );
        }

        // Stub padding: a dangling edge on a segment's LAST commit protrudes
        // into the row below; keep the column reserved for it.
        for i in 0..n {
            let start = conn_starts[i] as usize;
            let end = conn_starts[i + 1] as usize;
            if conn_specs_flat[start..end]
                .iter()
                .any(|s| matches!(s, ConnSpec::Dangling))
            {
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
                    }
                }
            }

            let mut free: BTreeSet<u32> = BTreeSet::new();
            let mut busy_cols: BTreeSet<u32> = BTreeSet::new();
            let mut busy: BinaryHeap<Reverse<(usize, u32)>> = BinaryHeap::new();
            // Mainline holds column 0 for the whole window.
            busy_cols.insert(MAINLINE_COLUMN);
            busy.push(Reverse((
                segments[MAINLINE_SEGMENT].alloc_until(window_end),
                MAINLINE_COLUMN,
            )));
            if !hinted_intervals.is_empty() {
                // Any column in 1..width not yet in `busy_cols` starts in `free`
                // (conflict checks against `hinted_intervals` guard its spans).
                for col in 1..width {
                    free.insert(col);
                }
            }

            for s in 1..seg_count {
                let start = segments[s].alloc_from;
                let until = segments[s].alloc_until(window_end);
                while let Some(&Reverse((exp_until, column))) = busy.peek() {
                    if exp_until < start {
                        busy.pop();
                        busy_cols.remove(&column);
                        free.insert(column);
                    } else {
                        break;
                    }
                }

                if allocated[s] {
                    let column = segments[s].column;
                    free.remove(&column);
                    busy_cols.insert(column);
                    busy.push(Reverse((until, column)));
                    continue;
                }

                // Collect anchor columns for crossing-aware selection.
                let mut anchors = [0u32; 2];
                let mut anchor_len = 0usize;
                if let Some(p) = segments[s].spawn_from {
                    if allocated[p] {
                        anchors[anchor_len] = segments[p].column;
                        anchor_len += 1;
                    }
                }
                if let Some(t) = segments[s].close_into {
                    if allocated[t] {
                        anchors[anchor_len] = segments[t].column;
                        anchor_len += 1;
                    }
                }
                let anchors = &anchors[..anchor_len];

                let column =
                    choose_free_column(&free, &busy_cols, &hinted_intervals, anchors, start, until);
                let column = match column {
                    Some(c) => {
                        free.remove(&c);
                        c
                    }
                    None => {
                        let c = width;
                        width += 1;
                        c
                    }
                };
                segments[s].column = column;
                allocated[s] = true;
                busy_cols.insert(column);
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

        // ---- Pass 3: emit rows. ------------------------------------------
        // Sweep the visual spans using flat intrusive linked lists (zero
        // per-row Vec allocations) so each row snapshots exactly the columns
        // occupied by a node, a pass-through, or a pending reservation —
        // sorted ascending by construction.
        let mut start_head: Vec<u32> = vec![u32::MAX; n + 1];
        let mut start_next: Vec<u32> = vec![u32::MAX; segments.len()];
        let mut end_head: Vec<u32> = vec![u32::MAX; n + 1];
        let mut end_next: Vec<u32> = vec![u32::MAX; segments.len()];
        for (s, seg) in segments.iter().enumerate() {
            let sr = seg.visual_from.min(n);
            start_next[s] = start_head[sr];
            start_head[sr] = s as u32;
            let er = (seg.last_row + 1).min(n);
            end_next[s] = end_head[er];
            end_head[er] = s as u32;
        }

        const USE_DENSE_LIMIT: usize = 256;
        let use_dense = (width as usize) <= USE_DENSE_LIMIT;
        let mut dense_active: Vec<u32> = if use_dense {
            vec![u32::MAX; width as usize]
        } else {
            Vec::new()
        };
        let mut dense_count: usize = 0;
        let mut sparse_active: BTreeMap<u32, u32> = BTreeMap::new();

        let mut visual_rows = Vec::with_capacity(n);
        for (i, commit) in commits.into_iter().enumerate() {
            if use_dense {
                let mut cur = end_head[i];
                while cur != u32::MAX {
                    let s = cur as usize;
                    let col = segments[s].column as usize;
                    if dense_active[col] != u32::MAX {
                        dense_active[col] = u32::MAX;
                        dense_count -= 1;
                    }
                    cur = end_next[s];
                }
                let mut cur = start_head[i];
                while cur != u32::MAX {
                    let s = cur as usize;
                    let col = segments[s].column as usize;
                    if dense_active[col] == u32::MAX {
                        dense_count += 1;
                    }
                    dense_active[col] = segments[s].color;
                    cur = start_next[s];
                }
            } else {
                let mut cur = end_head[i];
                while cur != u32::MAX {
                    let s = cur as usize;
                    sparse_active.remove(&segments[s].column);
                    cur = end_next[s];
                }
                let mut cur = start_head[i];
                while cur != u32::MAX {
                    let s = cur as usize;
                    sparse_active.insert(segments[s].column, segments[s].color);
                    cur = start_next[s];
                }
            }

            let seg = &segments[seg_of_row[i]];
            let lane = seg.column;
            let color = seg.color;

            let (active_lanes, active_lane_colors) = if use_dense {
                let mut lanes = Vec::with_capacity(dense_count);
                let mut colors = Vec::with_capacity(dense_count);
                for (col, &lane_color) in dense_active.iter().enumerate() {
                    if lane_color != u32::MAX {
                        lanes.push(col as u32);
                        colors.push(lane_color);
                    }
                }
                (lanes, colors)
            } else {
                let mut lanes = Vec::with_capacity(sparse_active.len());
                let mut colors = Vec::with_capacity(sparse_active.len());
                for (&column, &lane_color) in sparse_active.iter() {
                    lanes.push(column);
                    colors.push(lane_color);
                }
                (lanes, colors)
            };

            let c_start = conn_starts[i] as usize;
            let c_end = conn_starts[i + 1] as usize;
            let connections = conn_specs_flat[c_start..c_end]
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
                })
                .collect();

            let is_merge = commit.parent_ids.len() > 1;
            let is_root = commit.parent_ids.is_empty();
            visual_rows.push(VisualCommitRow {
                id: commit.id,
                parent_ids: commit.parent_ids,
                summary: commit.summary,
                author_name: commit.author_name,
                author_email: commit.author_email,
                timestamp: commit.timestamp,
                lane,
                color_index: color,
                active_lanes,
                active_lane_colors,
                connections,
                is_merge,
                is_root,
                is_mainline: seg_of_row[i] == MAINLINE_SEGMENT,
                supernode: None,
            });
        }

        visual_rows
    }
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
/// horizontal edge crossings against currently active columns (`busy_cols`)
/// for the segment's known `anchors`, breaking ties deterministically by
/// lowest column index.
fn choose_free_column(
    free: &BTreeSet<u32>,
    busy_cols: &BTreeSet<u32>,
    hinted_intervals: &HashMap<u32, Vec<(usize, usize)>>,
    anchors: &[u32],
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
    if anchors.is_empty() {
        return free.iter().copied().find(|&c| is_usable(c));
    }

    let crossing_cost = |col: u32| -> usize {
        let mut cost = 0usize;
        for &anchor in anchors {
            let lo = col.min(anchor);
            let hi = col.max(anchor);
            if lo + 1 < hi {
                cost += busy_cols.range((Excluded(lo), Excluded(hi))).count();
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
        for &anchor in anchors {
            if let Some(&left) = free.range(..anchor).next_back() {
                consider(left);
            }
            if let Some(&right) = free.range(anchor..).next() {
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

        let result = solver.solve(commits.to_vec());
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

        let result = solver.solve(commits.to_vec());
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
        let rows = solver.solve(commits.to_vec());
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
        let rows = solver.solve(commits.to_vec());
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
        let rows = solver.solve(commits.to_vec());
        assert_eq!(rows[0].connections.len(), 1);
        assert!(rows[0].connections[0].is_dangling);
        assert!(!rows[1].connections.iter().any(|c| c.is_dangling));
    }

    #[test]
    fn test_in_window_parents_are_not_dangling() {
        let mut solver = LaneSolver::new(12);
        let commits = vec![make_commit("c2", vec!["c1"]), make_commit("c1", vec![])];
        let rows = solver.solve(commits.to_vec());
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
        let rows = solver.solve(commits.to_vec());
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

        let result = solver.solve(all_commits.to_vec());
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
        let rows = solver.solve(all_commits.to_vec());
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
        let rows = solver.solve(commits.to_vec());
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
        let rows = solver.solve(commits.to_vec());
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
        let rows = solver.solve(commits.to_vec());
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
        let rows = solver.solve(commits.to_vec());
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
        let rows = solver.solve(commits.to_vec());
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
        let rows = solver.solve(commits.to_vec());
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
        let rows = solver.solve(commits.to_vec());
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
        let rows = solver.solve(commits.to_vec());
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
        let rows = solver.solve(commits.to_vec());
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
        let rows = LaneSolver::new(12).solve_with_mainline(commits.to_vec(), &hint(&["m2"], None));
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
        let rows = LaneSolver::new(12).solve(commits.to_vec());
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
        let rows = LaneSolver::new(12).solve_with_mainline(commits.to_vec(), &hint(&["m2"], None));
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
        let rows =
            LaneSolver::new(12).solve_with_mainline(commits.to_vec(), &hint(&["m2", "o2"], None));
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
        let rows =
            LaneSolver::new(12).solve_with_mainline(commits.to_vec(), &hint(&["m2", "o1"], None));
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
        let rows =
            LaneSolver::new(12).solve_with_mainline(commits.to_vec(), &hint(&["m2"], Some("h2")));
        assert_eq!(mainline_ids(&rows), vec!["m2", "m1"]);
        assert_eq!(lane_of(&rows, "h2"), 1);

        // Branch tip absent: HEAD anchors.
        let rows = LaneSolver::new(12)
            .solve_with_mainline(commits.to_vec(), &hint(&["absent"], Some("h2")));
        assert_eq!(mainline_ids(&rows), vec!["h2", "h1", "m2", "m1"]);
        assert_eq!(max_lane_used(&rows), 0);

        // Nothing resolves: the newest commit anchors.
        let rows = LaneSolver::new(12).solve_with_mainline(
            commits.to_vec(),
            &hint(&["absent", ""], Some("also-absent")),
        );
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
        let rows = LaneSolver::new(4).solve_with_mainline(commits.to_vec(), &hint(&["m2"], None));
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
        let rows = LaneSolver::new(12).solve(commits.to_vec());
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
        let rows = LaneSolver::new(12).solve_with_mainline(commits.to_vec(), &hint(&["m3"], None));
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

    /// Ownership transfer: `solve_with_mainline` consumes owned `Vec<RawCommitNode>`
    /// and moves every commit string buffer into `VisualCommitRow` without cloning.
    #[test]
    fn test_solve_with_mainline_moves_commit_strings_without_cloning() {
        let commits = vec![
            RawCommitNode {
                id: "1111111111111111111111111111111111111111".to_string(),
                parent_ids: vec![
                    "2222222222222222222222222222222222222222".to_string(),
                    "3333333333333333333333333333333333333333".to_string(),
                ],
                timestamp: 1_700_000_002,
                author_name: "Ada Lovelace".to_string(),
                author_email: "ada@example.com".to_string(),
                summary: "Merge feature into mainline".to_string(),
            },
            RawCommitNode {
                id: "3333333333333333333333333333333333333333".to_string(),
                parent_ids: vec!["2222222222222222222222222222222222222222".to_string()],
                timestamp: 1_700_000_001,
                author_name: "Grace Hopper".to_string(),
                author_email: "grace@example.com".to_string(),
                summary: "Feature work".to_string(),
            },
            RawCommitNode {
                id: "2222222222222222222222222222222222222222".to_string(),
                parent_ids: vec![],
                timestamp: 1_700_000_000,
                author_name: "Alan Turing".to_string(),
                author_email: "alan@example.com".to_string(),
                summary: "Initial commit".to_string(),
            },
        ];

        // Record exact heap buffer addresses before ownership transfer.
        let expected_ptrs: Vec<_> = commits
            .iter()
            .map(|c| {
                (
                    c.id.as_ptr(),
                    c.parent_ids.as_ptr(),
                    c.parent_ids.iter().map(|p| p.as_ptr()).collect::<Vec<_>>(),
                    c.summary.as_ptr(),
                    c.author_name.as_ptr(),
                    c.author_email.as_ptr(),
                )
            })
            .collect();

        let hint = MainlineHint {
            branch_tips: vec!["1111111111111111111111111111111111111111".to_string()],
            fallback_tip: None,
        };
        let rows = LaneSolver::new(12).solve_with_mainline(commits, &hint);
        assert_eq!(rows.len(), expected_ptrs.len());

        for (i, (row, ptrs)) in rows.iter().zip(expected_ptrs.iter()).enumerate() {
            assert_eq!(row.id.as_ptr(), ptrs.0, "row {i} id was cloned");
            assert_eq!(
                row.parent_ids.as_ptr(),
                ptrs.1,
                "row {i} parent_ids vec was cloned"
            );
            let parent_ptrs: Vec<_> = row.parent_ids.iter().map(|p| p.as_ptr()).collect();
            assert_eq!(parent_ptrs, ptrs.2, "row {i} parent_id string was cloned");
            assert_eq!(row.summary.as_ptr(), ptrs.3, "row {i} summary was cloned");
            assert_eq!(
                row.author_name.as_ptr(),
                ptrs.4,
                "row {i} author_name was cloned"
            );
            assert_eq!(
                row.author_email.as_ptr(),
                ptrs.5,
                "row {i} author_email was cloned"
            );
        }
    }
}
