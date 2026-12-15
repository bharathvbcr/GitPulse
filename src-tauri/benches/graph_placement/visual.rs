//! Deterministic ASCII lane diagram, compact SVG renderer, and visual diff
//! engine for bounded tangled subgraph windows.
//!
//! Artifact sizes are bounded by clamping subgraph windows to
//! `[MIN_WINDOW_ROWS..=MAX_WINDOW_ROWS]` (or fewer when the history itself is
//! shorter) so CI pull request artifacts stay compact and fast to inspect.

use std::collections::HashMap;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use waylode_lib::graph::{LaneConnection, VisualCommitRow};

use crate::evaluator::{evaluate_placement, PlacementMetrics};

/// Default number of rows rendered in a visual subgraph snapshot.
pub const DEFAULT_WINDOW_ROWS: usize = 120;
/// Hard upper bound on rendered subgraph rows to keep artifacts compact.
pub const MAX_WINDOW_ROWS: usize = 300;

/// Compact palette matching GitPulse's lane colors (mainline first).
const PALETTE: [&str; 12] = [
    "#3b82f6", // 0: mainline blue
    "#10b981", // 1: emerald
    "#f59e0b", // 2: amber
    "#ec4899", // 3: pink
    "#8b5cf6", // 4: violet
    "#06b6d4", // 5: cyan
    "#f97316", // 6: orange
    "#84cc16", // 7: lime
    "#ef4444", // 8: red
    "#14b8a6", // 9: teal
    "#a855f7", // 10: purple
    "#6366f1", // 11: indigo
];

/// Serializable bounded subgraph row stored in `*.layout.json` snapshots for
/// deterministic before/after visual diffing.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SnapshotRow {
    pub index: usize,
    pub id: String,
    pub lane: u32,
    pub color_index: u32,
    pub active_lanes: Vec<u32>,
    pub active_lane_colors: Vec<u32>,
    pub connections: Vec<LaneConnection>,
    pub is_merge: bool,
    pub is_root: bool,
    pub is_mainline: bool,
}

/// Serializable layout snapshot for a bounded subgraph window.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LayoutSnapshot {
    pub schema: u32,
    pub fixture: String,
    pub window_start: usize,
    pub window_size: usize,
    pub total_rows: usize,
    pub metrics: PlacementMetrics,
    pub rows: Vec<SnapshotRow>,
}

/// Extracts a bounded [`LayoutSnapshot`] from a solved layout.
pub fn build_layout_snapshot(
    fixture: &str,
    rows: &[VisualCommitRow],
    window_start: usize,
    window_size: usize,
) -> LayoutSnapshot {
    let clamped_size = window_size.clamp(1, MAX_WINDOW_ROWS);
    let start = window_start.min(rows.len());
    let end = start.saturating_add(clamped_size).min(rows.len());
    let slice = &rows[start..end];
    let metrics = evaluate_placement(slice);

    let snap_rows = slice
        .iter()
        .enumerate()
        .map(|(offset, row)| SnapshotRow {
            index: start + offset,
            id: row.id.clone(),
            lane: row.lane,
            color_index: row.color_index,
            active_lanes: row.active_lanes.clone(),
            active_lane_colors: row.active_lane_colors.clone(),
            connections: row.connections.clone(),
            is_merge: row.is_merge,
            is_root: row.is_root,
            is_mainline: row.is_mainline,
        })
        .collect();

    LayoutSnapshot {
        schema: 1,
        fixture: fixture.to_string(),
        window_start: start,
        window_size: end - start,
        total_rows: rows.len(),
        metrics,
        rows: snap_rows,
    }
}

/// Shortens a commit id to at most 8 characters for compact ASCII/SVG labels.
fn short_id(id: &str) -> &str {
    if id.len() > 8 {
        &id[..8]
    } else {
        id
    }
}

/// Renders a deterministic ASCII lane diagram for a [`LayoutSnapshot`].
pub fn render_ascii(snapshot: &LayoutSnapshot) -> String {
    let mut out = String::new();
    let max_cols = snapshot.metrics.max_width.max(1) as usize;

    let _ = writeln!(
        out,
        "# Fixture: {} | Window: {}..{} (of {})",
        snapshot.fixture,
        snapshot.window_start,
        snapshot.window_start + snapshot.window_size,
        snapshot.total_rows
    );
    let _ = writeln!(
        out,
        "# Metrics: crossings={} lanes={} max_width={} mean_width={:.3} edge_length={} edge_bends={}",
        snapshot.metrics.crossings,
        snapshot.metrics.total_lanes,
        snapshot.metrics.max_width,
        snapshot.metrics.mean_width,
        snapshot.metrics.edge_length,
        snapshot.metrics.edge_bends,
    );
    let _ = writeln!(out);

    for row in &snapshot.rows {
        let mut cells: Vec<char> = vec![' '; max_cols * 2];
        for &lane in &row.active_lanes {
            let pos = (lane as usize) * 2;
            if pos < cells.len() {
                cells[pos] = '|';
            }
        }
        let node_pos = (row.lane as usize) * 2;
        if node_pos < cells.len() {
            cells[node_pos] = if row.is_mainline {
                'M'
            } else if row.is_merge {
                '@'
            } else if row.is_root {
                'o'
            } else {
                '*'
            };
        }

        // Annotate horizontal merge/branch connectors on the row line.
        for conn in &row.connections {
            if conn.is_dangling {
                if node_pos + 1 < cells.len() && cells[node_pos + 1] == ' ' {
                    cells[node_pos + 1] = '!';
                }
                continue;
            }
            if conn.from_lane != conn.to_lane {
                let lo = (conn.from_lane.min(conn.to_lane) as usize) * 2;
                let hi = (conn.from_lane.max(conn.to_lane) as usize) * 2;
                let end = hi.min(cells.len());
                for cell in cells.iter_mut().take(end).skip(lo + 1) {
                    if *cell == ' ' {
                        *cell = '-';
                    } else if *cell == '|' {
                        *cell = '+';
                    }
                }
            }
        }

        let diagram: String = cells.into_iter().collect();
        let edges: Vec<String> = row
            .connections
            .iter()
            .map(|c| {
                if c.is_dangling {
                    format!("L{}->?", c.from_lane)
                } else {
                    format!("L{}->L{}(+{})", c.from_lane, c.to_lane, c.to_row_offset)
                }
            })
            .collect();
        let _ = writeln!(
            out,
            "{:>4} {:<8} {}  [{}]",
            row.index,
            short_id(&row.id),
            diagram.trim_end(),
            edges.join(", ")
        );
    }

    out
}

/// XML-escapes text content for deterministic SVG output.
fn xml_escape(input: &str) -> String {
    let mut escaped = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            other => escaped.push(other),
        }
    }
    escaped
}

#[inline]
fn lane_color(color_index: u32) -> &'static str {
    PALETTE[(color_index as usize) % PALETTE.len()]
}

/// Renders a compact, deterministic SVG snapshot for a [`LayoutSnapshot`].
pub fn render_svg(snapshot: &LayoutSnapshot) -> String {
    const ROW_H: usize = 16;
    const COL_W: usize = 14;
    const PAD_X: usize = 16;
    const HEADER_H: usize = 42;
    const LABEL_W: usize = 110;

    let max_cols = snapshot.metrics.max_width.max(1) as usize;
    let graph_x = PAD_X + LABEL_W;
    let width = (graph_x + max_cols * COL_W + PAD_X * 2).max(460);
    let height = HEADER_H + snapshot.rows.len() * ROW_H + 16;

    let mut svg = String::with_capacity(snapshot.rows.len() * 220 + 1024);
    let _ = writeln!(
        svg,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}">"#
    );
    let _ = writeln!(
        svg,
        r##"  <rect width="100%" height="100%" fill="#0f172a"/>"##
    );
    let _ = writeln!(
        svg,
        r##"  <text x="{PAD_X}" y="18" fill="#f8fafc" font-family="ui-monospace,SFMono-Regular,Menlo,monospace" font-size="12" font-weight="600">{} ({}..{})</text>"##,
        xml_escape(&snapshot.fixture),
        snapshot.window_start,
        snapshot.window_start + snapshot.window_size
    );
    let _ = writeln!(
        svg,
        r##"  <text x="{PAD_X}" y="33" fill="#94a3b8" font-family="ui-monospace,SFMono-Regular,Menlo,monospace" font-size="10">crossings={}  lanes={}  max_w={}  mean_w={:.2}  bends={}  len={}</text>"##,
        snapshot.metrics.crossings,
        snapshot.metrics.total_lanes,
        snapshot.metrics.max_width,
        snapshot.metrics.mean_width,
        snapshot.metrics.edge_bends,
        snapshot.metrics.edge_length,
    );

    render_svg_panel(
        &mut svg, snapshot, PAD_X, graph_x, HEADER_H, ROW_H, COL_W, None,
    );

    svg.push_str("</svg>\n");
    svg
}

#[allow(clippy::too_many_arguments)]
fn render_svg_panel(
    svg: &mut String,
    snapshot: &LayoutSnapshot,
    label_x: usize,
    graph_x: usize,
    top_y: usize,
    row_h: usize,
    col_w: usize,
    changed_ids: Option<&HashMap<String, &str>>,
) {
    let row_y = |idx: usize| top_y + idx * row_h + row_h / 2;
    let lane_x = |lane: u32| graph_x + (lane as usize) * col_w + col_w / 2;

    // 1. Optional changed-row highlight bands.
    if let Some(changed) = changed_ids {
        for (i, row) in snapshot.rows.iter().enumerate() {
            if let Some(&fill) = changed.get(&row.id) {
                let y = top_y + i * row_h;
                let band_w =
                    (graph_x - label_x) + (snapshot.metrics.max_width.max(1) as usize) * col_w + 8;
                let _ = writeln!(
                    svg,
                    r#"  <rect x="{}" y="{y}" width="{band_w}" height="{row_h}" fill="{fill}" fill-opacity="0.18"/>"#,
                    label_x.saturating_sub(4)
                );
            }
        }
    }

    // 2. Vertical pass-through lane rails.
    for (i, row) in snapshot.rows.iter().enumerate() {
        let y0 = top_y + i * row_h;
        let y1 = y0 + row_h;
        for (idx, &lane) in row.active_lanes.iter().enumerate() {
            let color = lane_color(row.active_lane_colors.get(idx).copied().unwrap_or(lane));
            let x = lane_x(lane);
            let _ = writeln!(
                svg,
                r#"  <line x1="{x}" y1="{y0}" x2="{x}" y2="{y1}" stroke="{color}" stroke-width="1.6" stroke-opacity="0.7"/>"#
            );
        }
    }

    // 3. Connections (curves for lane transitions, stubs for dangling edges).
    for (i, row) in snapshot.rows.iter().enumerate() {
        let y1 = row_y(i);
        let x1 = lane_x(row.lane);
        for conn in &row.connections {
            let color = lane_color(conn.color_index);
            if conn.is_dangling {
                let y2 = y1 + row_h / 2;
                let _ = writeln!(
                    svg,
                    r#"  <line x1="{x1}" y1="{y1}" x2="{x1}" y2="{y2}" stroke="{color}" stroke-width="1.5" stroke-dasharray="2,2"/>"#
                );
                continue;
            }
            if conn.from_lane == conn.to_lane {
                continue;
            }
            let x2 = lane_x(conn.to_lane);
            let target_local = i.saturating_add(conn.to_row_offset as usize);
            let y2 = if target_local < snapshot.rows.len() {
                row_y(target_local)
            } else {
                top_y + snapshot.rows.len() * row_h
            };
            let mid_y = (y1 + y2) / 2;
            let _ = writeln!(
                svg,
                r#"  <path d="M {x1} {y1} C {x1} {mid_y}, {x2} {mid_y}, {x2} {y2}" fill="none" stroke="{color}" stroke-width="1.8" stroke-opacity="0.9"/>"#
            );
        }
    }

    // 4. Commit nodes and compact row labels.
    for (i, row) in snapshot.rows.iter().enumerate() {
        let y = row_y(i);
        let x = lane_x(row.lane);
        let color = lane_color(row.color_index);
        let radius = if row.is_merge { "4.2" } else { "3.2" };
        let stroke = if row.is_mainline {
            "#f8fafc"
        } else {
            "#0f172a"
        };
        let _ = writeln!(
            svg,
            r#"  <circle cx="{x}" cy="{y}" r="{radius}" fill="{color}" stroke="{stroke}" stroke-width="1.2"/>"#
        );
        let _ = writeln!(
            svg,
            r##"  <text x="{label_x}" y="{}" fill="#cbd5e1" font-family="ui-monospace,SFMono-Regular,Menlo,monospace" font-size="9">{:>4} {}</text>"##,
            y + 3,
            row.index,
            xml_escape(short_id(&row.id))
        );
    }
}

/// Difference for a single commit row between two [`LayoutSnapshot`] runs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RowDiff {
    pub index: usize,
    pub id: String,
    pub before_lane: Option<u32>,
    pub after_lane: Option<u32>,
    pub edges_changed: bool,
    pub before_edges: Vec<String>,
    pub after_edges: Vec<String>,
}

/// Machine-readable diff summary between two [`LayoutSnapshot`] runs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LayoutDiff {
    pub fixture: String,
    pub rows_compared: usize,
    pub lane_changes: usize,
    pub edge_changes: usize,
    pub delta_crossings: i64,
    pub delta_total_lanes: i64,
    pub delta_max_width: i64,
    pub delta_mean_width_milli: i64,
    pub delta_edge_length: i64,
    pub delta_edge_bends: i64,
    pub changed_rows: Vec<RowDiff>,
}

fn format_edges(conns: &[LaneConnection]) -> Vec<String> {
    conns
        .iter()
        .map(|c| {
            if c.is_dangling {
                format!("L{}->?", c.from_lane)
            } else {
                format!("L{}->L{}(+{})", c.from_lane, c.to_lane, c.to_row_offset)
            }
        })
        .collect()
}

/// Computes lane, edge, and metric deltas between `before` and `after`.
pub fn diff_snapshots(before: &LayoutSnapshot, after: &LayoutSnapshot) -> LayoutDiff {
    let before_map: HashMap<&str, &SnapshotRow> = before
        .rows
        .iter()
        .map(|row| (row.id.as_str(), row))
        .collect();

    let mut lane_changes = 0usize;
    let mut edge_changes = 0usize;
    let mut changed_rows = Vec::new();

    for after_row in &after.rows {
        let before_row = before_map.get(after_row.id.as_str()).copied();
        let before_lane = before_row.map(|r| r.lane);
        let after_lane = Some(after_row.lane);
        let lane_changed = before_lane != after_lane;

        let before_edges = before_row.map_or_else(Vec::new, |r| format_edges(&r.connections));
        let after_edges = format_edges(&after_row.connections);
        let edges_changed = before_edges != after_edges;

        if lane_changed {
            lane_changes += 1;
        }
        if edges_changed {
            edge_changes += 1;
        }
        if lane_changed || edges_changed {
            changed_rows.push(RowDiff {
                index: after_row.index,
                id: after_row.id.clone(),
                before_lane,
                after_lane,
                edges_changed,
                before_edges,
                after_edges,
            });
        }
    }

    LayoutDiff {
        fixture: after.fixture.clone(),
        rows_compared: after.rows.len(),
        lane_changes,
        edge_changes,
        delta_crossings: after.metrics.crossings as i64 - before.metrics.crossings as i64,
        delta_total_lanes: after.metrics.total_lanes as i64 - before.metrics.total_lanes as i64,
        delta_max_width: after.metrics.max_width as i64 - before.metrics.max_width as i64,
        delta_mean_width_milli: after.metrics.mean_width_milli as i64
            - before.metrics.mean_width_milli as i64,
        delta_edge_length: after.metrics.edge_length as i64 - before.metrics.edge_length as i64,
        delta_edge_bends: after.metrics.edge_bends as i64 - before.metrics.edge_bends as i64,
        changed_rows,
    }
}

/// Renders a readable ASCII diff highlighting metric deltas, lane moves, and
/// edge changes between `before` and `after`.
pub fn render_diff_ascii(
    before: &LayoutSnapshot,
    after: &LayoutSnapshot,
    diff: &LayoutDiff,
) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# Placement Visual Diff: {}", diff.fixture);
    let _ = writeln!(
        out,
        "# Rows compared: {} | Lane changes: {} | Edge changes: {}",
        diff.rows_compared, diff.lane_changes, diff.edge_changes
    );
    let _ = writeln!(
        out,
        "# Deltas: crossings={:+} lanes={:+} max_width={:+} mean_width_milli={:+} edge_length={:+} edge_bends={:+}",
        diff.delta_crossings,
        diff.delta_total_lanes,
        diff.delta_max_width,
        diff.delta_mean_width_milli,
        diff.delta_edge_length,
        diff.delta_edge_bends,
    );
    let _ = writeln!(out);

    if diff.changed_rows.is_empty() {
        let _ = writeln!(out, "(no lane or edge changes between before and after)");
        return out;
    }

    let before_lines: HashMap<&str, &SnapshotRow> =
        before.rows.iter().map(|r| (r.id.as_str(), r)).collect();
    let after_lines: HashMap<&str, &SnapshotRow> =
        after.rows.iter().map(|r| (r.id.as_str(), r)).collect();

    for change in &diff.changed_rows {
        let lane_note = match (change.before_lane, change.after_lane) {
            (Some(b), Some(a)) if b != a => format!("lane L{b} -> L{a}"),
            (None, Some(a)) => format!("added on L{a}"),
            (Some(b), None) => format!("removed from L{b}"),
            (Some(l), Some(_)) => format!("lane L{l} (edges changed)"),
            (None, None) => "unchanged".to_string(),
        };
        let _ = writeln!(
            out,
            "@@ row {:>4} {} ({}) @@",
            change.index,
            short_id(&change.id),
            lane_note
        );
        if let Some(b_row) = before_lines.get(change.id.as_str()) {
            let _ = writeln!(
                out,
                "- L{:<2} active={:?} edges=[{}]",
                b_row.lane,
                b_row.active_lanes,
                change.before_edges.join(", ")
            );
        }
        if let Some(a_row) = after_lines.get(change.id.as_str()) {
            let _ = writeln!(
                out,
                "+ L{:<2} active={:?} edges=[{}]",
                a_row.lane,
                a_row.active_lanes,
                change.after_edges.join(", ")
            );
        }
    }

    out
}

/// Renders a side-by-side SVG visual diff (Before on left, After on right)
/// highlighting rows with lane or edge changes and summarizing metric deltas.
pub fn render_diff_svg(
    before: &LayoutSnapshot,
    after: &LayoutSnapshot,
    diff: &LayoutDiff,
) -> String {
    const ROW_H: usize = 16;
    const COL_W: usize = 14;
    const PAD_X: usize = 16;
    const HEADER_H: usize = 62;
    const LABEL_W: usize = 110;
    const GAP_X: usize = 36;

    let before_cols = before.metrics.max_width.max(1) as usize;
    let after_cols = after.metrics.max_width.max(1) as usize;
    let left_panel_w = LABEL_W + before_cols * COL_W + PAD_X;
    let right_panel_w = LABEL_W + after_cols * COL_W + PAD_X;
    let total_w = (PAD_X + left_panel_w + GAP_X + right_panel_w + PAD_X).max(680);
    let max_rows = before.rows.len().max(after.rows.len());
    let total_h = HEADER_H + max_rows * ROW_H + 16;

    let before_changed: HashMap<String, &str> = diff
        .changed_rows
        .iter()
        .map(|c| (c.id.clone(), "#ef4444"))
        .collect();
    let after_changed: HashMap<String, &str> = diff
        .changed_rows
        .iter()
        .map(|c| (c.id.clone(), "#10b981"))
        .collect();

    let mut svg = String::with_capacity(max_rows * 440 + 1536);
    let _ = writeln!(
        svg,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{total_w}" height="{total_h}" viewBox="0 0 {total_w} {total_h}">"#
    );
    let _ = writeln!(
        svg,
        r##"  <rect width="100%" height="100%" fill="#0f172a"/>"##
    );
    let _ = writeln!(
        svg,
        r##"  <text x="{PAD_X}" y="20" fill="#f8fafc" font-family="ui-monospace,SFMono-Regular,Menlo,monospace" font-size="13" font-weight="600">Placement Visual Diff: {}</text>"##,
        xml_escape(&diff.fixture)
    );
    let _ = writeln!(
        svg,
        r##"  <text x="{PAD_X}" y="36" fill="#94a3b8" font-family="ui-monospace,SFMono-Regular,Menlo,monospace" font-size="10">lane_changes={}  edge_changes={}  Δcrossings={:+}  Δmax_w={:+}  Δmean_w_milli={:+}  Δbends={:+}  Δlen={:+}</text>"##,
        diff.lane_changes,
        diff.edge_changes,
        diff.delta_crossings,
        diff.delta_max_width,
        diff.delta_mean_width_milli,
        diff.delta_edge_bends,
        diff.delta_edge_length,
    );

    let left_x = PAD_X;
    let right_x = PAD_X + left_panel_w + GAP_X;
    let _ = writeln!(
        svg,
        r##"  <text x="{left_x}" y="54" fill="#fca5a5" font-family="ui-monospace,SFMono-Regular,Menlo,monospace" font-size="10" font-weight="600">BEFORE (crossings={}, max_w={})</text>"##,
        before.metrics.crossings, before.metrics.max_width
    );
    let _ = writeln!(
        svg,
        r##"  <text x="{right_x}" y="54" fill="#6ee7b7" font-family="ui-monospace,SFMono-Regular,Menlo,monospace" font-size="10" font-weight="600">AFTER (crossings={}, max_w={})</text>"##,
        after.metrics.crossings, after.metrics.max_width
    );
    let divider_x = PAD_X + left_panel_w + GAP_X / 2;
    let _ = writeln!(
        svg,
        r##"  <line x1="{divider_x}" y1="46" x2="{divider_x}" y2="{}" stroke="#334155" stroke-width="1"/>"##,
        total_h - 8
    );

    render_svg_panel(
        &mut svg,
        before,
        left_x,
        left_x + LABEL_W,
        HEADER_H,
        ROW_H,
        COL_W,
        Some(&before_changed),
    );
    render_svg_panel(
        &mut svg,
        after,
        right_x,
        right_x + LABEL_W,
        HEADER_H,
        ROW_H,
        COL_W,
        Some(&after_changed),
    );

    svg.push_str("</svg>\n");
    svg
}
