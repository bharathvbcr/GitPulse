// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Rows for the tests of the model.

use crate::wire::{LaneConnection, SupernodeKind, SupernodeMetadata, VisualCommitRow};

pub fn row(id: &str) -> VisualCommitRow {
    VisualCommitRow {
        id: id.into(),
        summary: id.into(),
        author_name: "ada".into(),
        author_email: "ada@example.com".into(),
        timestamp: 1,
        active_lanes: vec![0],
        active_lane_colors: vec![0],
        ..Default::default()
    }
}

pub fn edge(from: u32, to: u32, rows: u32) -> LaneConnection {
    LaneConnection {
        from_lane: from,
        to_lane: to,
        to_row_offset: rows,
        color_index: from,
        ..Default::default()
    }
}

pub fn supernode(commits: usize) -> SupernodeMetadata {
    SupernodeMetadata {
        span_id: "span:lin:0123456789abcdef".into(),
        commit_count: commits,
        head_commit_id: "c1".into(),
        tail_commit_id: format!("c{commits}"),
        kind: SupernodeKind::LinearRun,
    }
}
