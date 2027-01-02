// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Where the branch lines and commits of the graph are, and what a pointer is
//! over. No drawing here: the view paints these shapes. Ported from
//! `src/lib/canvas/{GraphRenderer,graphEdges,laneDisplay}.ts`. The web view
//! paints into cached strips; this one paints the rows on screen each time, so
//! the strip bookkeeping has no counterpart.

use std::collections::HashMap;
use std::ops::Range;

use crate::wire::{LaneConnection, VisualCommitRow};

/// Edges longer than this are found through the index, shorter ones by
/// looking back from the first row on screen.
pub const LOOKBACK_ROWS: usize = 60;
const STUB: f32 = 0.62;
/// The control distance that makes a cubic a quarter of a circle.
const ARC: f32 = 0.552_284_8;
const AVATAR_SLOP: f32 = 3.0;

const DARK: [u32; 12] = [
    0x00e5ff, 0xb388ff, 0xff9100, 0x00e676, 0xff4081, 0x2979ff, 0xffd600, 0xff5252, 0x1de9b6,
    0x7c4dff, 0xaeea00, 0xe040fb,
];
const LIGHT: [u32; 12] = [
    0x007791, 0x6b3fa0, 0xb85600, 0x0b7a43, 0xb81d53, 0x1352c4, 0x8a6a00, 0xb82525, 0x00796b,
    0x4a26ab, 0x4b7800, 0x8e1ea8,
];

/// The colour of a branch, as the web view paints it.
pub fn branch_color(index: u32, dark: bool) -> u32 {
    let colors = if dark { &DARK } else { &LIGHT };
    colors[index as usize % colors.len()]
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    pub row: f32,
    pub lane: f32,
    pub node: f32,
    pub merge: f32,
    pub line: f32,
    pub origin: f32,
    pub avatar: f32,
    pub avatar_gap: f32,
}

pub const COMPACT: Metrics = Metrics {
    row: 26.0,
    lane: 18.0,
    node: 3.5,
    merge: 4.5,
    line: 2.0,
    origin: 14.0,
    avatar: 6.0,
    avatar_gap: 9.0,
};
pub const COMFORTABLE: Metrics = Metrics {
    row: 36.0,
    lane: 30.0,
    node: 5.0,
    merge: 6.5,
    line: 2.5,
    origin: 20.0,
    avatar: 8.0,
    avatar_gap: 9.0,
};

#[derive(Clone, Debug, PartialEq)]
pub struct Pill {
    pub label: String,
    pub width: f32,
    pub height: f32,
    pub font: f32,
}

impl Metrics {
    pub fn lane_x(&self, lane: u32) -> f32 {
        self.origin + lane as f32 * self.lane
    }

    pub fn row_y(&self, row: usize) -> f32 {
        row as f32 * self.row + self.row / 2.0
    }

    pub fn radius(&self, row: &VisualCommitRow) -> f32 {
        if row.is_merge {
            self.merge
        } else {
            self.node
        }
    }

    /// The "+14" badge of a row that stands for folded commits.
    pub fn pill(&self, row: &VisualCommitRow) -> Option<Pill> {
        let label = format!("+{}", row.supernode.as_ref()?.commit_count.max(1));
        let (font, height, letter, pad) = if self.row <= 28.0 {
            (8.0, 13.0, 4.8, 7.0)
        } else {
            (9.0, 16.0, 5.6, 9.0)
        };
        let width = (label.len() as f32 * letter + pad).ceil().max(height + 4.0);
        Some(Pill {
            label,
            width,
            height,
            font,
        })
    }

    /// The width of a slot for author pictures after the lanes.
    pub fn avatar_slot(&self) -> f32 {
        self.avatar * 2.0 + self.avatar_gap
    }
}

/// The row an edge ends on, when it is below this one and loaded.
fn target(at: usize, line: &LaneConnection, rows: usize) -> Option<usize> {
    let target = at.checked_add(line.to_row_offset as usize)?;
    (target > at && target < rows).then_some(target)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Edge {
    pub child: usize,
    pub target: usize,
    pub from: u32,
    pub to: u32,
    pub color: u32,
    pub merge: bool,
}

fn edge(child: usize, line: &LaneConnection, rows: usize) -> Option<Edge> {
    if line.is_dangling {
        return None;
    }
    Some(Edge {
        child,
        target: target(child, line, rows)?,
        from: line.from_lane,
        to: line.to_lane,
        color: line.color_index,
        merge: line.is_merge,
    })
}

#[derive(Clone, Copy, Debug)]
struct Span {
    first: usize,
    last: usize,
    child: usize,
    /// The furthest `last` of this and every earlier span.
    furthest: usize,
}

/// What a page of rows is asked often, found once.
#[derive(Clone, Debug, Default)]
pub struct GraphIndex {
    long: Vec<Edge>,
    commits: HashMap<u32, Vec<usize>>,
    closing: HashMap<u32, Vec<Span>>,
    max_lane: u32,
}

impl GraphIndex {
    pub fn new(rows: &[VisualCommitRow]) -> Self {
        let mut index = Self::default();
        for (at, row) in rows.iter().enumerate() {
            index.commits.entry(row.lane).or_default().push(at);
            index.max_lane = index.max_lane.max(row.lane);
            for lane in &row.active_lanes {
                index.max_lane = index.max_lane.max(*lane);
            }
            for line in &row.connections {
                index.max_lane = index.max_lane.max(line.from_lane);
                if !line.is_dangling {
                    index.max_lane = index.max_lane.max(line.to_lane);
                }
                let Some(edge) = edge(at, line, rows.len()) else {
                    continue;
                };
                if edge.target - at > LOOKBACK_ROWS {
                    index.long.push(edge);
                }
                if !edge.merge && edge.from != edge.to && edge.target > at + 1 {
                    let spans = index.closing.entry(edge.from).or_default();
                    let last = edge.target - 1;
                    let furthest = spans.last().map_or(0, |span| span.furthest).max(last);
                    spans.push(Span {
                        first: at + 1,
                        last,
                        child: at,
                        furthest,
                    });
                }
            }
        }
        index
    }

    pub fn max_lane(&self) -> u32 {
        self.max_lane
    }

    /// The closing line drawn on `lane` at `row`: its child and its end.
    fn closing(&self, row: usize, lane: u32) -> Option<(usize, usize)> {
        let spans = self.closing.get(&lane)?;
        let upto = spans.partition_point(|span| span.first <= row);
        for span in spans[..upto].iter().rev() {
            if span.last >= row {
                return Some((span.child, span.last + 1));
            }
            if span.furthest < row {
                return None;
            }
        }
        None
    }

    /// The commit nearest to `row` on `lane`, the one below when both are as far.
    fn occupant(&self, row: usize, lane: u32) -> Option<usize> {
        let list = self.commits.get(&lane)?;
        let at = list.partition_point(|commit| *commit < row);
        let below = list.get(at).copied();
        let above = at.checked_sub(1).map(|at| list[at]);
        match (above, below) {
            (Some(above), Some(below)) if below - row > row - above => Some(above),
            (above, below) => below.or(above),
        }
    }

    /// Every edge that crosses or touches the rows on screen.
    pub fn edges(&self, rows: &[VisualCommitRow], shown: Range<usize>) -> Vec<Edge> {
        let end = shown.end.min(rows.len());
        let crossing = |edge: &Edge| edge.child < end && edge.target >= shown.start;
        let mut edges: Vec<Edge> = self.long.iter().filter(|e| crossing(e)).copied().collect();
        for (at, row) in rows
            .iter()
            .enumerate()
            .take(end)
            .skip(shown.start.saturating_sub(LOOKBACK_ROWS))
        {
            edges.extend(
                row.connections
                    .iter()
                    .filter_map(|line| edge(at, line, rows.len()))
                    .filter(|edge| edge.target - at <= LOOKBACK_ROWS && crossing(edge)),
            );
        }
        edges
    }
}

/// The lanes in use on one row, by their own numbers. A line's destination is
/// not in use on the row it leaves from.
pub fn live_lanes(row: &VisualCommitRow) -> Vec<u32> {
    let mut lanes: Vec<u32> = std::iter::once(row.lane)
        .chain(row.active_lanes.iter().copied())
        .chain(row.connections.iter().map(|line| line.from_lane))
        .collect();
    lanes.sort_unstable();
    lanes.dedup();
    lanes
}

/// A branch passing straight through some rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LaneRun {
    pub lane: u32,
    pub color: u32,
    pub first: usize,
    pub last: usize,
}

pub fn lane_runs(rows: &[VisualCommitRow], shown: Range<usize>) -> Vec<LaneRun> {
    let mut done = Vec::new();
    let mut open: Vec<LaneRun> = Vec::new();
    for (at, row) in rows.iter().enumerate().take(shown.end).skip(shown.start) {
        for (place, lane) in row.active_lanes.iter().enumerate() {
            if *lane == row.lane {
                continue;
            }
            let color = row.active_lane_colors.get(place).copied().unwrap_or(*lane);
            match open.iter_mut().find(|run| run.lane == *lane) {
                Some(run) if run.color == color => run.last = at,
                Some(run) => {
                    done.push(*run);
                    *run = LaneRun {
                        lane: *lane,
                        color,
                        first: at,
                        last: at,
                    };
                }
                None => open.push(LaneRun {
                    lane: *lane,
                    color,
                    first: at,
                    last: at,
                }),
            }
        }
        open.retain(|run| {
            if run.last < at {
                done.push(*run);
            }
            run.last == at
        });
    }
    done.extend(open);
    done
}

/// A parent that is not loaded: a short stub below the commit. Left out where
/// a live line down the same lane covers it.
pub fn stubs(rows: &[VisualCommitRow], shown: Range<usize>) -> Vec<(usize, u32, u32)> {
    let mut stubs = Vec::new();
    for (at, row) in rows.iter().enumerate().take(shown.end).skip(shown.start) {
        for line in row.connections.iter().filter(|line| line.is_dangling) {
            let covered = row.connections.iter().any(|other| {
                !other.is_dangling
                    && other.from_lane == line.from_lane
                    && other.to_lane == line.from_lane
            });
            if !covered {
                stubs.push((at, line.from_lane, line.color_index));
            }
        }
    }
    stubs
}

/// How far a stub reaches: to where it is drawn strong, and to its end.
pub fn stub_reach(metrics: &Metrics) -> (f32, f32) {
    (metrics.row * STUB * 0.6, metrics.row * STUB)
}

type Point = (f32, f32);

/// One step of a drawn line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    Move(Point),
    Line(Point),
    /// Two control points and the end.
    Curve(Point, Point, Point),
}

/// The line from a commit to its parent. A merge turns off at the commit; a
/// branch that ends turns at its parent.
pub fn connector(from: Point, to: Point, merge: bool, row: f32) -> Vec<Step> {
    let straight = vec![Step::Move(from), Step::Line(to)];
    if (from.0 - to.0).abs() < 0.5 || to.1 <= from.1 {
        return straight;
    }
    let radius = (row * 0.5)
        .min((to.0 - from.0).abs() / 2.0)
        .min((to.1 - from.1).abs() / 2.0);
    if radius < 0.75 {
        return straight;
    }
    let side = if to.0 > from.0 { radius } else { -radius };
    let mut steps = vec![Step::Move(from)];
    if merge {
        let turn = to.0 - side;
        if (turn - from.0).abs() > 0.1 {
            steps.push(Step::Line((turn, from.1)));
        }
        steps.push(Step::Curve(
            (to.0 - side * (1.0 - ARC), from.1),
            (to.0, from.1 + radius * (1.0 - ARC)),
            (to.0, from.1 + radius),
        ));
        if to.1 > from.1 + radius + 0.1 {
            steps.push(Step::Line(to));
        }
    } else {
        let turn = to.1 - radius;
        if turn > from.1 + 0.1 {
            steps.push(Step::Line((from.0, turn)));
        }
        steps.push(Step::Curve(
            (from.0, to.1 - radius * (1.0 - ARC)),
            (from.0 + side * (1.0 - ARC), to.1),
            (from.0 + side, to.1),
        ));
        if (to.0 - (from.0 + side)).abs() > 0.1 {
            steps.push(Step::Line(to));
        }
    }
    steps
}

/// The width the lanes need.
pub fn measure(metrics: &Metrics, rows: &[VisualCommitRow], index: &GraphIndex) -> f32 {
    let widest = rows
        .iter()
        .filter(|row| row.lane == index.max_lane)
        .filter_map(|row| metrics.pill(row))
        .fold(metrics.node, |most, pill| most.max(pill.width / 2.0));
    metrics.lane_x(index.max_lane) + widest + metrics.origin
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HitKind {
    Node,
    Lane,
    /// A branch's last line down to where it joins.
    Connector,
    Avatar,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hit {
    pub kind: HitKind,
    pub row: usize,
    /// Where a connector joins.
    pub joins: Option<usize>,
}

/// What is at a point of the whole graph, `y` counted from the first row.
pub fn hit(
    metrics: &Metrics,
    rows: &[VisualCommitRow],
    index: &GraphIndex,
    x: f32,
    y: f32,
    avatar_x: Option<f32>,
) -> Option<Hit> {
    if !x.is_finite() || !y.is_finite() || y < 0.0 || metrics.row <= 0.0 {
        return None;
    }
    let at = (y / metrics.row) as usize;
    let row = rows.get(at)?;
    let found = |kind, row, joins| Some(Hit { kind, row, joins });
    let slop = (metrics.radius(row) + 4.0).max(metrics.line / 2.0 + 4.0);
    let half = metrics
        .pill(row)
        .map_or(slop, |pill| slop.max(pill.width / 2.0 + 3.0));
    if (x - metrics.lane_x(row.lane)).abs() <= half {
        return found(HitKind::Node, at, None);
    }
    for lane in live_lanes(row) {
        if lane != row.lane && (x - metrics.lane_x(lane)).abs() <= slop {
            if let Some(commit) = index.occupant(at, lane) {
                return found(HitKind::Lane, commit, None);
            }
        }
    }
    let lane = ((x - metrics.origin) / metrics.lane).round();
    if lane >= 0.0 && (x - metrics.lane_x(lane as u32)).abs() <= slop {
        if let Some((child, joins)) = index.closing(at, lane as u32) {
            return found(HitKind::Connector, child, Some(joins));
        }
    }
    avatar_x
        .filter(|center| (x - center).abs() <= metrics.avatar + AVATAR_SLOP)
        .and_then(|_| found(HitKind::Avatar, at, None))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::fixture::{edge as line, row, supernode};

    const M: Metrics = COMFORTABLE;

    fn plain(lane: u32, active: &[u32]) -> VisualCommitRow {
        VisualCommitRow {
            lane,
            active_lanes: active.to_vec(),
            active_lane_colors: active.to_vec(),
            ..row("x")
        }
    }

    /// Main on lane 0, and a branch on lane 1 whose last commit, at row 1,
    /// joins main at `joins`.
    fn closing(joins: usize) -> Vec<VisualCommitRow> {
        let mut rows = vec![
            VisualCommitRow {
                connections: vec![line(0, 0, 2)],
                ..plain(0, &[0, 1])
            },
            VisualCommitRow {
                id: "closer".into(),
                connections: vec![line(1, 0, joins as u32 - 1)],
                ..plain(1, &[0, 1])
            },
        ];
        for _ in 2..joins {
            rows.push(VisualCommitRow {
                connections: vec![line(0, 0, 1)],
                ..plain(0, &[0])
            });
        }
        rows.push(plain(0, &[0]));
        rows
    }

    fn probe(rows: &[VisualCommitRow], lane: u32, at: usize) -> Option<Hit> {
        let index = GraphIndex::new(rows);
        hit(&M, rows, &index, M.lane_x(lane), M.row_y(at), None)
    }

    #[test]
    fn a_closing_line_belongs_to_the_commit_it_leaves() {
        let rows = closing(8);
        for at in [2, 4, 6, 7] {
            let hit = probe(&rows, 1, at).unwrap();
            assert_eq!(
                (hit.kind, hit.row, hit.joins),
                (HitKind::Connector, 1, Some(8))
            );
        }
        assert_eq!(probe(&closing(200), 1, 130).unwrap().row, 1);
    }

    #[test]
    fn commits_and_passing_branches_come_first() {
        let rows = closing(8);
        assert_eq!(probe(&rows, 1, 1).unwrap().kind, HitKind::Node);
        assert_eq!(probe(&rows, 0, 8).unwrap().row, 8);
        let lane = probe(&rows, 0, 1).unwrap();
        assert_eq!((lane.kind, lane.joins), (HitKind::Lane, None));
    }

    #[test]
    fn stubs_and_merge_lines_are_not_closing_lines() {
        let rows = vec![
            VisualCommitRow {
                is_merge: true,
                connections: vec![
                    LaneConnection {
                        is_dangling: true,
                        ..line(1, 1, 1)
                    },
                    LaneConnection {
                        is_merge: true,
                        ..line(1, 2, 3)
                    },
                ],
                ..plain(1, &[0])
            },
            plain(0, &[0, 2]),
            plain(0, &[0, 2]),
            plain(2, &[0, 2]),
        ];
        assert_eq!(probe(&rows, 1, 2), None);
        let peel = probe(&rows, 2, 2).unwrap();
        assert_eq!((peel.kind, peel.row), (HitKind::Lane, 3));
    }

    #[test]
    fn a_commit_on_the_lane_wins_over_a_line_crossing_it() {
        let mut rows = closing(8);
        rows[4] = plain(1, &[0, 1]);
        let hit = probe(&rows, 1, 4).unwrap();
        assert_eq!((hit.kind, hit.row), (HitKind::Node, 4));
    }

    #[test]
    fn nothing_is_hit_outside_the_rows() {
        let rows = closing(3);
        let index = GraphIndex::new(&rows);
        for (x, y) in [
            (f32::NAN, 1.0),
            (20.0, -1.0),
            (20.0, 9_999.0),
            (500.0, 10.0),
        ] {
            assert_eq!(hit(&M, &rows, &index, x, y, None), None);
        }
        let avatar = hit(&M, &rows, &index, 130.0, 10.0, Some(128.0)).unwrap();
        assert_eq!(avatar.kind, HitKind::Avatar);
    }

    #[test]
    fn a_folded_row_is_hit_across_its_badge_and_widens_the_lanes() {
        let mut rows = vec![plain(1, &[0, 1])];
        let bare = measure(&M, &rows, &GraphIndex::new(&rows));
        rows[0].supernode = Some(supernode(120));
        let index = GraphIndex::new(&rows);
        let hit = hit(&M, &rows, &index, M.lane_x(1) + 12.0, M.row_y(0), None);
        assert_eq!(hit.unwrap().kind, HitKind::Node);
        assert_eq!(M.pill(&rows[0]).unwrap().label, "+120");
        assert!(measure(&M, &rows, &index) > bare);
    }

    #[test]
    fn live_lanes_are_those_in_use_on_the_row() {
        assert_eq!(live_lanes(&plain(8, &[0, 8])), [0, 8]);
        let with = |line| VisualCommitRow {
            connections: vec![line],
            ..plain(0, &[0])
        };
        assert_eq!(live_lanes(&with(line(5, 0, 1))), [0, 5]);
        assert_eq!(live_lanes(&with(line(0, 5, 1))), [0]);
    }

    #[test]
    fn the_last_lane_counts_live_lines_but_not_stubs() {
        let most = |rows: &[VisualCommitRow]| GraphIndex::new(rows).max_lane();
        assert_eq!(most(&[]), 0);
        assert_eq!(most(&[plain(0, &[0, 8]), plain(8, &[8])]), 8);
        let mut row = plain(0, &[0]);
        row.connections = vec![line(0, 6, 1)];
        assert_eq!(most(&[row.clone()]), 6);
        row.connections[0].is_dangling = true;
        assert_eq!(most(&[row]), 0);
    }

    #[test]
    fn finds_long_and_short_edges_that_cross_the_screen() {
        let mut rows = vec![plain(0, &[0]); 600];
        rows[100].connections = vec![line(0, 1, 400)];
        rows[480].connections = vec![line(0, 1, 30), line(0, 1, 9_000)];
        rows[470].connections = vec![line(0, 1, 2)];
        let index = GraphIndex::new(&rows);
        let children = |shown: Range<usize>| {
            index
                .edges(&rows, shown)
                .iter()
                .map(|edge| edge.child)
                .collect::<Vec<_>>()
        };
        assert_eq!(children(495..520), [100, 480]);
        assert_eq!(children(505..520), [480]);
        assert_eq!(children(300..310), [100]);
        assert!(children(590..600).is_empty());
    }

    #[test]
    fn a_passing_branch_is_one_line_until_its_colour_changes() {
        let mut rows = vec![
            plain(0, &[0, 1]),
            plain(0, &[0, 1]),
            plain(0, &[0, 1]),
            plain(0, &[0]),
        ];
        rows[2].active_lane_colors = vec![0, 7];
        let runs = lane_runs(&rows, 0..4);
        let run = |color, first, last| LaneRun {
            lane: 1,
            color,
            first,
            last,
        };
        assert_eq!(runs, [run(1, 0, 1), run(7, 2, 2)]);
    }

    #[test]
    fn a_stub_is_left_out_under_a_live_line() {
        let dangling = LaneConnection {
            is_dangling: true,
            ..line(0, 0, 1)
        };
        let mut row = plain(0, &[0]);
        row.connections = vec![dangling.clone()];
        assert_eq!(stubs(&[row.clone()], 0..1), [(0, 0, 0)]);
        row.connections.push(line(0, 0, 1));
        assert!(stubs(&[row], 0..1).is_empty());
    }

    #[test]
    fn a_merge_turns_at_the_commit_and_a_closing_branch_at_its_end() {
        assert_eq!(connector((5.0, 0.0), (5.0, 9.0), false, 36.0).len(), 2);
        let merge = connector((0.0, 0.0), (60.0, 100.0), true, 36.0);
        assert_eq!(merge[1], Step::Line((42.0, 0.0)));
        assert_eq!(merge.last(), Some(&Step::Line((60.0, 100.0))));
        let close = connector((60.0, 0.0), (0.0, 100.0), false, 36.0);
        assert_eq!(close[1], Step::Line((60.0, 82.0)));
        assert_eq!(close.last(), Some(&Step::Line((0.0, 100.0))));
    }

    #[test]
    fn colours_repeat_after_twelve() {
        assert_eq!(branch_color(0, true), 0x00e5ff);
        assert_eq!(branch_color(12, true), branch_color(0, true));
        assert_eq!(branch_color(13, false), 0x6b3fa0);
    }
}
