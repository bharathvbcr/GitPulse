//! Deterministic placement quality evaluator over `&[VisualCommitRow]`.
//!
//! Computes layout quality metrics independent of wall-clock speed so pull
//! requests touching `LaneSolver` can be gated on deterministic layout
//! properties without shared-runner timing noise.

use std::collections::{BTreeSet, HashMap};

use serde::{Deserialize, Serialize};
use waylode_lib::graph::VisualCommitRow;

/// Deterministic placement quality summary for a solved commit graph layout.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PlacementMetrics {
    /// Number of commit rows evaluated.
    pub rows: u64,
    /// Total outgoing connections across all rows (including dangling stubs).
    pub connections: u64,
    /// Number of merge commits (`is_merge == true`).
    pub merges: u64,
    /// Number of root commits (`is_root == true`).
    pub roots: u64,
    /// Number of dangling connections (shallow boundaries or out-of-window parents).
    pub dangling: u64,
    /// Edge crossings: horizontal merge/close connector segments traversing
    /// strictly across intermediate active vertical lanes.
    pub crossings: u64,
    /// Distinct lane indices occupied anywhere in the layout.
    pub total_lanes: u64,
    /// Maximum visual column span (`max_lane + 1`) on any row.
    pub max_width: u64,
    /// Mean visual column span per row, as a floating-point value for reports.
    pub mean_width: f64,
    /// Mean visual column span per row scaled by 1,000 and rounded to the
    /// nearest integer, so CI quality ratchets can compare deterministically
    /// with integer precision.
    pub mean_width_milli: u64,
    /// Sum of Manhattan lengths (`|from_lane - to_lane| + to_row_offset`) over
    /// all live (non-dangling) connections.
    pub edge_length: u64,
    /// Mean Manhattan length per live edge scaled by 1,000.
    pub mean_edge_length_milli: u64,
    /// Count of live connections whose endpoint lane differs from the source
    /// lane (`from_lane != to_lane`).
    pub edge_bends: u64,
}

/// Visual column span of a single row (`max_lane + 1`, or 0 when empty).
#[inline]
fn row_span(row: &VisualCommitRow) -> u64 {
    row.active_lanes
        .iter()
        .copied()
        .chain(std::iter::once(row.lane))
        .max()
        .map_or(0, |lane| u64::from(lane) + 1)
}

/// Evaluates deterministic placement quality metrics over a solved layout.
pub fn evaluate_placement(rows: &[VisualCommitRow]) -> PlacementMetrics {
    if rows.is_empty() {
        return PlacementMetrics::default();
    }

    let mut distinct_lanes: BTreeSet<u32> = BTreeSet::new();
    let mut connections: u64 = 0;
    let mut live_edges: u64 = 0;
    let mut merges: u64 = 0;
    let mut roots: u64 = 0;
    let mut dangling: u64 = 0;
    let mut crossings: u64 = 0;
    let mut max_width: u64 = 0;
    let mut sum_width: u128 = 0;
    let mut edge_length: u64 = 0;
    let mut edge_bends: u64 = 0;

    for (row_idx, row) in rows.iter().enumerate() {
        distinct_lanes.insert(row.lane);
        for &lane in &row.active_lanes {
            distinct_lanes.insert(lane);
        }

        let span = row_span(row);
        max_width = max_width.max(span);
        sum_width += u128::from(span);

        if row.is_merge {
            merges += 1;
        }
        if row.is_root {
            roots += 1;
        }

        connections += row.connections.len() as u64;

        for conn in &row.connections {
            if conn.is_dangling {
                dangling += 1;
                continue;
            }
            live_edges += 1;
            let lane_delta = conn.from_lane.abs_diff(conn.to_lane);
            edge_length += u64::from(lane_delta) + u64::from(conn.to_row_offset);

            if conn.from_lane != conn.to_lane {
                edge_bends += 1;
                let lo = conn.from_lane.min(conn.to_lane);
                let hi = conn.from_lane.max(conn.to_lane);
                let target_idx = row_idx.saturating_add(conn.to_row_offset as usize);

                // Determine which row carries the horizontal connector segment:
                // - A peeling merge/spawn connector transitions horizontally right
                //   below `row_idx` (so `to_lane` is active on `row_idx + 1`).
                // - A closing connector descends on `from_lane` and bends into
                //   `to_lane` just above `target_idx`.
                let crossing_row_idx = if row_idx + 1 < rows.len()
                    && rows[row_idx + 1].active_lanes.contains(&conn.to_lane)
                {
                    row_idx + 1
                } else if target_idx > 0 && target_idx - 1 < rows.len() {
                    target_idx - 1
                } else {
                    row_idx
                };

                if let Some(cross_row) = rows.get(crossing_row_idx) {
                    let crossed = cross_row
                        .active_lanes
                        .iter()
                        .filter(|&&lane| lane > lo && lane < hi)
                        .count() as u64;
                    crossings += crossed;
                }
            }
        }
    }

    let row_count = rows.len() as u64;
    let mean_width = (sum_width as f64) / (row_count as f64);
    let mean_width_milli =
        ((sum_width * 1000 + u128::from(row_count / 2)) / u128::from(row_count)) as u64;
    let mean_edge_length_milli = if live_edges > 0 {
        ((u128::from(edge_length) * 1000 + u128::from(live_edges / 2)) / u128::from(live_edges))
            as u64
    } else {
        0
    };

    PlacementMetrics {
        rows: row_count,
        connections,
        merges,
        roots,
        dangling,
        crossings,
        total_lanes: distinct_lanes.len() as u64,
        max_width,
        mean_width,
        mean_width_milli,
        edge_length,
        mean_edge_length_milli,
        edge_bends,
    }
}

/// Counts how many commits present in both `before` and `after` changed their
/// assigned `lane` column.
///
/// Used to measure layout stability across incremental updates (for example,
/// when new commits arrive at the top of the history window).
pub fn stability_churn(before: &[VisualCommitRow], after: &[VisualCommitRow]) -> u64 {
    if before.is_empty() || after.is_empty() {
        return 0;
    }
    let before_lanes: HashMap<&str, u32> = before
        .iter()
        .map(|row| (row.id.as_str(), row.lane))
        .collect();
    let mut moved: u64 = 0;
    for row in after {
        if let Some(&prev_lane) = before_lanes.get(row.id.as_str()) {
            if prev_lane != row.lane {
                moved += 1;
            }
        }
    }
    moved
}
