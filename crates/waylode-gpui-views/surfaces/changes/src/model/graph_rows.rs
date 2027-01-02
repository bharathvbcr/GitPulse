// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the lanes of the history are drawn from. The geometry is that of
//! `src/lib/canvas/GraphRenderer.ts` at the rail's size.

use std::collections::HashMap;
use std::ops::Range;

use super::history_rail::lane_x;
use crate::wire::{CommitGraphPayload, LaneConnection, VisualCommitRow};

pub const DEFAULT_MAX_COMMITS: usize = 5_000;
pub const MAX_LOAD_COMMITS: usize = 100_000;
pub const LOAD_MORE_STEP: usize = 10_000;

/// How many commits to ask for next, until the most that is loaded.
pub fn next_load_limit(current: usize) -> Option<usize> {
    (current < MAX_LOAD_COMMITS).then(|| (current + LOAD_MORE_STEP).min(MAX_LOAD_COMMITS))
}

/// Connections this long are found by a list of their own, so that a frame
/// looks back over a few rows only.
const LOOK_BACK: usize = 64;

#[derive(Clone, Debug, Default)]
pub struct GraphRows {
    pub rows: Vec<VisualCommitRow>,
    pub head: Option<String>,
    pub has_more: bool,
    pub warnings: Vec<String>,
    refs: HashMap<String, Vec<String>>,
    /// `(row, connection)` of the long ones.
    long: Vec<(usize, usize)>,
    /// Commits of each author, by address.
    authors: HashMap<String, usize>,
    /// The commit a side branch is merged by.
    merged_by: HashMap<String, usize>,
    lanes: u32,
}

/// A line between two rows, in rows from the top of the list.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Edge {
    pub from: (f32, usize),
    pub to: (f32, usize),
    pub merge: bool,
    pub color: u32,
}

fn author_key(row: &VisualCommitRow) -> String {
    let email = row.author_email.trim().to_lowercase();
    if email.is_empty() {
        row.author_name.trim().to_lowercase()
    } else {
        email
    }
}

impl GraphRows {
    pub fn new(payload: CommitGraphPayload) -> Self {
        let mut refs: HashMap<String, Vec<String>> = HashMap::new();
        for decoration in payload.refs {
            let names = refs.entry(decoration.commit_id).or_default();
            // The branch that is checked out is named first.
            if decoration.is_head {
                names.insert(0, decoration.name);
            } else {
                names.push(decoration.name);
            }
        }
        let rows = payload.rows;
        let mut long = Vec::new();
        let mut lanes = 0;
        let mut authors: HashMap<String, usize> = HashMap::new();
        let mut merged_by = HashMap::new();
        for (at, row) in rows.iter().enumerate() {
            *authors.entry(author_key(row)).or_default() += 1;
            let own = [row.lane]
                .into_iter()
                .chain(row.active_lanes.iter().copied());
            lanes = own.fold(lanes, u32::max);
            for (c, connection) in row.connections.iter().enumerate() {
                lanes = lanes.max(connection.to_lane).max(connection.from_lane);
                if connection.to_row_offset as usize > LOOK_BACK {
                    long.push((at, c));
                }
            }
            for parent in row.parent_ids.iter().skip(1) {
                merged_by.entry(parent.clone()).or_insert(at);
            }
        }
        Self {
            rows,
            head: payload.head_id,
            has_more: payload.has_more,
            warnings: payload.warnings,
            refs,
            long,
            authors,
            merged_by,
            lanes,
        }
    }

    pub fn refs_of(&self, commit: &str) -> &[String] {
        self.refs.get(commit).map_or(&[], Vec::as_slice)
    }

    pub fn commits_by_author_of(&self, row: &VisualCommitRow) -> usize {
        self.authors.get(&author_key(row)).copied().unwrap_or(0)
    }

    pub fn merged_by(&self, commit: &str) -> Option<&VisualCommitRow> {
        self.rows.get(*self.merged_by.get(commit)?)
    }

    pub fn index_of(&self, commit: &str) -> Option<usize> {
        let exact = self.rows.iter().position(|row| row.id == commit);
        exact.or_else(|| {
            self.rows
                .iter()
                .position(|row| super::history_rail::same_commit(&row.id, commit))
        })
    }

    /// The width all lanes need.
    pub fn lanes_width(&self) -> f32 {
        lane_x(self.lanes) + super::history_rail::ORIGIN_X
    }

    /// Lanes that pass a row without touching its commit: `(lane, color)`.
    pub fn passing(&self, row: usize) -> impl Iterator<Item = (u32, u32)> + '_ {
        self.rows.get(row).into_iter().flat_map(|row| {
            let colors = row
                .active_lane_colors
                .iter()
                .map(Some)
                .chain(std::iter::repeat(None));
            row.active_lanes
                .iter()
                .zip(colors)
                .filter(|(lane, _)| **lane != row.lane)
                .map(|(lane, color)| (*lane, color.copied().unwrap_or(*lane)))
        })
    }

    /// The lines that cross these rows.
    pub fn edges(&self, rows: Range<usize>) -> Vec<Edge> {
        let first = rows.start.saturating_sub(LOOK_BACK);
        let near = (first..rows.end.min(self.rows.len()))
            .flat_map(|at| (0..self.rows[at].connections.len()).map(move |c| (at, c)))
            .filter(|(at, c)| self.rows[*at].connections[*c].to_row_offset as usize <= LOOK_BACK);
        let edge = |(at, c): (usize, usize)| {
            let connection: &LaneConnection = &self.rows[at].connections[c];
            let to = at + connection.to_row_offset as usize;
            let seen = at < rows.end && to >= rows.start && to < self.rows.len();
            (seen && !connection.is_dangling).then(|| Edge {
                from: (lane_x(connection.from_lane), at),
                to: (lane_x(connection.to_lane), to),
                merge: connection.is_merge,
                color: connection.color_index,
            })
        };
        near.chain(self.long.iter().copied())
            .filter_map(edge)
            .collect()
    }

    /// Stubs under a row whose parent is not in the list: `(lane, color)`.
    pub fn stubs(&self, row: usize) -> impl Iterator<Item = (u32, u32)> + '_ {
        let connections = self.rows.get(row).map_or(&[][..], |row| &row.connections);
        connections
            .iter()
            .filter(|stub| {
                stub.is_dangling
                    && !connections.iter().any(|other| {
                        !other.is_dangling
                            && other.from_lane == stub.from_lane
                            && other.to_lane == stub.from_lane
                    })
            })
            .map(|stub| (stub.from_lane, stub.color_index))
    }

    /// Parents that are not in the list.
    pub fn missing_parents<'a>(&'a self, row: &'a VisualCommitRow) -> Vec<&'a str> {
        if !row
            .connections
            .iter()
            .any(|connection| connection.is_dangling)
        {
            return Vec::new();
        }
        let parents = row.parent_ids.iter().map(String::as_str);
        parents
            .filter(|parent| !self.rows.iter().any(|row| row.id == *parent))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::RefDecoration;

    fn row(id: &str, parents: &[&str], connections: Vec<LaneConnection>) -> VisualCommitRow {
        VisualCommitRow {
            id: id.into(),
            parent_ids: parents.iter().map(|parent| parent.to_string()).collect(),
            connections,
            ..VisualCommitRow::default()
        }
    }

    fn down(rows: u32, lane: u32) -> LaneConnection {
        LaneConnection {
            to_lane: lane,
            to_row_offset: rows,
            ..LaneConnection::default()
        }
    }

    #[test]
    fn a_page_more_is_asked_for_until_the_ceiling() {
        assert_eq!(next_load_limit(5_000), Some(15_000));
        assert_eq!(next_load_limit(95_000), Some(100_000));
        assert_eq!(next_load_limit(100_000), None);
    }

    #[test]
    fn a_long_line_is_drawn_wherever_it_passes() {
        let mut rows = vec![row("a", &["z"], vec![down(199, 2)])];
        rows.extend((1..200).map(|at| row(&format!("r{at}"), &[], vec![])));
        rows[150].connections = vec![down(1, 0)];
        let graph = GraphRows::new(CommitGraphPayload {
            rows,
            ..CommitGraphPayload::default()
        });
        assert_eq!(graph.edges(100..120).len(), 1);
        assert_eq!(graph.edges(140..160).len(), 2);
        assert_eq!(graph.edges(151..152).len(), 2, "one ends here");
        assert_eq!(graph.edges(152..160).len(), 1);
        assert_eq!(graph.lanes_width(), lane_x(2) + 9.);
    }

    #[test]
    fn the_checked_out_branch_is_named_first() {
        let name = |name: &str, is_head| RefDecoration {
            name: name.into(),
            commit_id: "a".into(),
            is_head,
            ..RefDecoration::default()
        };
        let mut lost = down(0, 0);
        lost.is_dangling = true;
        let graph = GraphRows::new(CommitGraphPayload {
            rows: vec![
                row("m", &["b", "a"], vec![]),
                row("a", &["gone"], vec![lost]),
            ],
            refs: vec![name("v1", false), name("main", true)],
            ..CommitGraphPayload::default()
        });
        assert_eq!(graph.refs_of("a"), ["main", "v1"]);
        assert_eq!(graph.merged_by("a").map(|row| row.id.as_str()), Some("m"));
        assert_eq!(graph.missing_parents(&graph.rows[1]), ["gone"]);
        assert_eq!(graph.stubs(1).count(), 1);
        assert!(graph.missing_parents(&graph.rows[0]).is_empty());
    }
}
