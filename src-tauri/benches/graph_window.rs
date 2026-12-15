//! What one graph window costs once git has answered: assembling and
//! lane-solving it, serializing it, decoding it, and the size of the
//! `unchanged` answer that replaces the payload when a revision token still
//! names the state.
//!
//! Run with `cargo bench --manifest-path src-tauri/Cargo.toml --bench graph_window`
//! (`-- --smoke` for 3 samples, `-- --json <path>` for the report).
//!
//! The performance audit of 2026-11-09 could not say what a 100,000-row
//! "load more" window costs after the walk: how long the lane solve takes and
//! how many bytes cross the IPC boundary. Its estimate (45-60 MB) was inferred
//! from a row's key count. These rows measure it.
//!
//! Rows, at 5k / 30k / 100k commits:
//!
//! * `assemble`: `assemble_commit_graph` on generated history, which is the
//!   lane solve (`LaneSolver::solve_with_mainline`) plus the mainline lookup
//!   and the payload around it. Counters: rows, connections.
//! * `serialize`: `serde_json::to_vec` of that payload, as the IPC layer does
//!   before it hands the bytes to the WebView. Counter: `payload_bytes`.
//! * `decode`: `serde_json::from_slice` into a `Value`, a stand-in for the
//!   WebView's `JSON.parse` (same bytes, same allocation shape; the real parse
//!   is not measured here).
//! * `unchanged payload serialize`: serializing a hand-built `unchanged`
//!   struct, nothing else. Its counter, `payload_bytes`, is the O(1) the token
//!   buys on the wire. Its time is NOT the cost of an unchanged reload, which
//!   also stats every ref file and runs the HEAD, refs, default-branch and
//!   hidden-ref probes; that path is not measured here.
//!
//! # Fixture
//!
//! Generated in process, no repository, newest first. A mainline with a
//! two-parent merge every 12th commit joining a three-commit side branch, so
//! the solver allocates and frees columns as a real history does. Subjects
//! are ~55 characters and the author a normal name and address: the
//! audit measured GitPulse's real rows at about 1.7x the size of the
//! `git log` fixture's. This is a synthetic shape; a real repository's width
//! and subject lengths move the byte counts, which is why they are counters
//! of THIS fixture and not a prediction for another.

mod common;

use std::collections::HashMap;

use common::{interleave, Case, Report, Sample};
use waylode_lib::analyzer::CommitFilter;
use waylode_lib::commands::{assemble_commit_graph, CommitGraphPayload, GraphNotes};
use waylode_lib::graph::{RawCommitNode, VisualCommitRow, MAINLINE_COLOR};

const SIZES: [(&str, usize); 3] = [("5k", 5_000), ("30k", 30_000), ("100k", 100_000)];
const TANGLED_SIZE: usize = 5_000;
const FIRST_WINDOW_SIZE: usize = 500;
const ADJACENT_REUSE_ROWS: usize = 2;

fn node(n: usize, parents: Vec<String>) -> RawCommitNode {
    RawCommitNode {
        id: format!("{n:040x}"),
        parent_ids: parents,
        timestamp: 1_700_000_000 + n as i64,
        author_name: "Ada Lovelace".to_string(),
        author_email: "ada.lovelace@example.com".to_string(),
        summary: format!("fix(graph): keep lane {n} straight across the merge window"),
    }
}

/// Newest first, `count` commits: ids count down from `count`, parents are the
/// next lower id (first parent the mainline), and every 12th mainline commit
/// is a merge of a three-commit side branch.
fn history(count: usize) -> Vec<RawCommitNode> {
    let mut commits = Vec::with_capacity(count);
    let mut next = count;
    while next > 0 && commits.len() < count {
        // A merge at `next`: first parent next-4, second parent the tip of a
        // side branch next-3 -> next-2 -> next-1 whose root is next-4.
        if next > 5 && next.is_multiple_of(12) {
            commits.push(node(
                next,
                vec![format!("{:040x}", next - 4), format!("{:040x}", next - 1)],
            ));
            commits.push(node(next - 1, vec![format!("{:040x}", next - 2)]));
            commits.push(node(next - 2, vec![format!("{:040x}", next - 3)]));
            commits.push(node(next - 3, vec![format!("{:040x}", next - 4)]));
            next -= 4;
        } else {
            let parents = if next > 1 {
                vec![format!("{:040x}", next - 1)]
            } else {
                Vec::new()
            };
            commits.push(node(next, parents));
            next -= 1;
        }
    }
    commits.truncate(count);
    commits
}

/// Deterministic tangled multi-branch fixture with 20 concurrent active
/// branches (exceeding the 12-color palette), frequent cross-branch merges,
/// and rapid branch churn to stress palette exhaustion and column reuse.
fn tangled_history(count: usize) -> Vec<RawCommitNode> {
    const BRANCHES: usize = 20;
    let mut commits = Vec::with_capacity(count);
    let mut rng: u64 = 0x5EED_CAFE_1234_5678;
    let mut next_rand = || -> u64 {
        rng = rng
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        rng >> 16
    };

    // Build newest-first in topological order: every parent of row `i` sits at
    // an index `> i`. Track the next commit index owned by each branch slot
    // (slot 0 is the mainline).
    let mut branch_of_row: Vec<usize> = Vec::with_capacity(count);
    let mut next_on_branch: Vec<Vec<usize>> = vec![Vec::new(); BRANCHES];
    for i in 0..count {
        let branch = if i == 0 || i + 1 == count || (i % 7 == 0) {
            0
        } else {
            1 + (next_rand() as usize % (BRANCHES - 1))
        };
        branch_of_row.push(branch);
        next_on_branch[branch].push(i);
    }

    let mut pos_in_branch = [0usize; BRANCHES];
    for (i, &b) in branch_of_row.iter().enumerate() {
        pos_in_branch[b] += 1;
        let mut parents = Vec::new();
        if let Some(&next_row) = next_on_branch[b].get(pos_in_branch[b]) {
            parents.push(format!("{:040x}", count - next_row));
        } else if i + 1 < count {
            // Close branch into the nearest later mainline commit.
            if let Some(&main_row) = next_on_branch[0].iter().find(|&&r| r > i) {
                parents.push(format!("{:040x}", count - main_row));
            }
        }
        // Periodically add a second parent from another active branch to
        // create cross-branch merges and branch churn.
        if i + 2 < count && (next_rand() % 5 == 0) {
            let other = (b + 1 + (next_rand() as usize % (BRANCHES - 1))) % BRANCHES;
            if let Some(&target_row) = next_on_branch[other].get(pos_in_branch[other]) {
                if target_row > i {
                    let pid = format!("{:040x}", count - target_row);
                    if !parents.contains(&pid) {
                        parents.push(pid);
                    }
                }
            }
        }
        commits.push(node(count - i, parents));
    }
    commits
}

#[derive(Default)]
struct LayoutMetrics {
    lanes: u64,
    max_width: u64,
    mean_width: f64,
    crossings: u64,
    edge_bends: u64,
    total_edge_length: u64,
    stability_score: f64,
    mainline_color_leaks: u64,
    avoid_violations: u64,
    adjacent_color_collisions: u64,
    edge_color_collisions: u64,
    zero_gap_recycles: u64,
}

fn measure_layout(rows: &[VisualCommitRow]) -> LayoutMetrics {
    let n = rows.len();
    if n == 0 {
        return LayoutMetrics::default();
    }

    let mut m = LayoutMetrics::default();
    let mut active_sum: u64 = 0;
    let mut first_parent_edges: u64 = 0;
    let mut straight_first_parent: u64 = 0;

    // Track per-column occupancy intervals directly from active_lanes/nodes to
    // detect column recycles and avoid violations.
    let mut last_seen_on_col: HashMap<u32, (usize, u32)> = HashMap::new();
    let mut active_prev_row: HashMap<u32, u32> = HashMap::new();

    for (i, row) in rows.iter().enumerate() {
        let row_max = row
            .active_lanes
            .iter()
            .copied()
            .chain(std::iter::once(row.lane))
            .chain(row.connections.iter().map(|c| c.to_lane))
            .max()
            .unwrap_or(0) as u64
            + 1;
        m.max_width = m.max_width.max(row_max);
        active_sum += row.active_lanes.len() as u64;

        if !row.is_mainline && row.color_index == MAINLINE_COLOR {
            m.mainline_color_leaks += 1;
        }

        // Adjacent active columns sharing a color on this row.
        for pair in row
            .active_lanes
            .iter()
            .zip(row.active_lane_colors.iter())
            .collect::<Vec<_>>()
            .windows(2)
        {
            if pair[0].0 + 1 == *pair[1].0 && pair[0].1 == pair[1].1 {
                m.adjacent_color_collisions += 1;
            }
        }

        // Detect new occupants on columns (column wasn't active on previous
        // row, or color changed on a zero-gap handoff).
        let mut active_this_row: HashMap<u32, u32> = HashMap::with_capacity(row.active_lanes.len());
        for (&lane, &color) in row.active_lanes.iter().zip(row.active_lane_colors.iter()) {
            active_this_row.insert(lane, color);
            if !active_prev_row.contains_key(&lane) {
                if let Some(&(prev_row, prev_color)) = last_seen_on_col.get(&lane) {
                    if prev_row + 1 == i {
                        m.zero_gap_recycles += 1;
                    }
                    if i <= prev_row + ADJACENT_REUSE_ROWS && prev_color == color {
                        m.avoid_violations += 1;
                    }
                }
            }
            last_seen_on_col.insert(lane, (i, color));
        }
        active_prev_row = active_this_row;

        for (k, conn) in row.connections.iter().enumerate() {
            if conn.is_dangling {
                continue;
            }
            let target_idx = i + conn.to_row_offset as usize;
            if target_idx >= n {
                continue;
            }
            m.total_edge_length += conn.to_row_offset as u64;
            if k == 0 {
                first_parent_edges += 1;
                if conn.from_lane == conn.to_lane {
                    straight_first_parent += 1;
                }
            }
            if conn.from_lane != conn.to_lane {
                m.edge_bends += 1;
                let lo = conn.from_lane.min(conn.to_lane);
                let hi = conn.from_lane.max(conn.to_lane);
                for &lane in &row.active_lanes {
                    if lane > lo && lane < hi {
                        m.crossings += 1;
                    }
                }
                if conn.is_merge {
                    if conn.color_index == row.color_index {
                        m.edge_color_collisions += 1;
                    }
                } else if conn.color_index == rows[target_idx].color_index {
                    m.edge_color_collisions += 1;
                }
            }
        }
    }

    m.lanes = m.max_width;
    m.mean_width = active_sum as f64 / n as f64;
    m.stability_score = if first_parent_edges > 0 {
        straight_first_parent as f64 / first_parent_edges as f64
    } else {
        1.0
    };
    m
}

fn assemble(commits: &[RawCommitNode]) -> CommitGraphPayload {
    assemble_commit_graph(
        commits.to_vec(),
        commits.len(),
        &CommitFilter::default(),
        Vec::new(),
        Some("main"),
        commits.first().map(|c| c.id.clone()),
        GraphNotes::default(),
    )
}

fn main() {
    let mut report = Report::new("graph_window");
    let opts = &report.opts;

    let fixtures: Vec<(&str, Vec<RawCommitNode>)> = SIZES
        .iter()
        .map(|(label, count)| (*label, history(*count)))
        .collect();
    let tangled_commits = tangled_history(TANGLED_SIZE);
    let first_window_commits = tangled_commits[..FIRST_WINDOW_SIZE].to_vec();
    let payloads: Vec<CommitGraphPayload> = fixtures.iter().map(|(_, c)| assemble(c)).collect();
    let encoded: Vec<Vec<u8>> = payloads
        .iter()
        .map(|p| serde_json::to_vec(p).expect("serialize payload"))
        .collect();
    let unchanged = CommitGraphPayload {
        rows: Vec::new(),
        head_id: fixtures[0].1.first().map(|c| c.id.clone()),
        refs: Vec::new(),
        has_more: false,
        warnings: Vec::new(),
        notices: Vec::new(),
        mainline_id: None,
        mainline_name: None,
        graph_token: Some("0123456789abcdef".to_string()),
        unchanged: true,
        window_unchanged: false,
    };

    let mut cases: Vec<Case> = Vec::new();
    for (index, (label, commits)) in fixtures.iter().enumerate() {
        let payload = &payloads[index];
        let bytes = &encoded[index];
        cases.push(Case::new(format!("assemble {label}"), move || {
            let payload = assemble(commits);
            let connections: usize = payload.rows.iter().map(|r| r.connections.len()).sum();
            let metrics = measure_layout(&payload.rows);
            std::hint::black_box(&payload);
            Sample::default()
                .counter("rows", payload.rows.len() as u64)
                .counter("connections", connections as u64)
                .counter("lanes", metrics.lanes)
                .counter("max_width", metrics.max_width)
                .counter("crossings", metrics.crossings)
                .counter("edge_bends", metrics.edge_bends)
                .counter("total_edge_length", metrics.total_edge_length)
                .counter("mainline_color_leaks", metrics.mainline_color_leaks)
                .counter("avoid_violations", metrics.avoid_violations)
                .counter(
                    "adjacent_color_collisions",
                    metrics.adjacent_color_collisions,
                )
                .counter("edge_color_collisions", metrics.edge_color_collisions)
                .counter("zero_gap_recycles", metrics.zero_gap_recycles)
                .metric("mean_width", metrics.mean_width)
                .metric("stability_score", metrics.stability_score)
        }));
        cases.push(Case::new(format!("serialize {label}"), move || {
            let out = serde_json::to_vec(payload).expect("serialize");
            std::hint::black_box(&out);
            Sample::default()
                .counter("rows", payload.rows.len() as u64)
                .counter("payload_bytes", out.len() as u64)
        }));
        cases.push(Case::new(format!("decode {label}"), move || {
            let value: serde_json::Value = serde_json::from_slice(bytes).expect("decode");
            std::hint::black_box(&value);
            Sample::default().counter("payload_bytes", bytes.len() as u64)
        }));
    }
    cases.push(Case::new("assemble tangled-first-500", || {
        let payload = assemble(&first_window_commits);
        let metrics = measure_layout(&payload.rows);
        std::hint::black_box(&payload);
        Sample::default()
            .counter("rows", payload.rows.len() as u64)
            .counter("lanes", metrics.lanes)
            .counter("max_width", metrics.max_width)
            .counter("crossings", metrics.crossings)
            .counter("edge_bends", metrics.edge_bends)
            .counter("total_edge_length", metrics.total_edge_length)
            .counter("mainline_color_leaks", metrics.mainline_color_leaks)
            .counter("avoid_violations", metrics.avoid_violations)
            .counter(
                "adjacent_color_collisions",
                metrics.adjacent_color_collisions,
            )
            .counter("edge_color_collisions", metrics.edge_color_collisions)
            .counter("zero_gap_recycles", metrics.zero_gap_recycles)
            .metric("mean_width", metrics.mean_width)
            .metric("stability_score", metrics.stability_score)
    }));
    cases.push(Case::new("assemble tangled-5k", || {
        let payload = assemble(&tangled_commits);
        let connections: usize = payload.rows.iter().map(|r| r.connections.len()).sum();
        let metrics = measure_layout(&payload.rows);
        std::hint::black_box(&payload);
        Sample::default()
            .counter("rows", payload.rows.len() as u64)
            .counter("connections", connections as u64)
            .counter("lanes", metrics.lanes)
            .counter("max_width", metrics.max_width)
            .counter("crossings", metrics.crossings)
            .counter("edge_bends", metrics.edge_bends)
            .counter("total_edge_length", metrics.total_edge_length)
            .counter("mainline_color_leaks", metrics.mainline_color_leaks)
            .counter("avoid_violations", metrics.avoid_violations)
            .counter(
                "adjacent_color_collisions",
                metrics.adjacent_color_collisions,
            )
            .counter("edge_color_collisions", metrics.edge_color_collisions)
            .counter("zero_gap_recycles", metrics.zero_gap_recycles)
            .metric("mean_width", metrics.mean_width)
            .metric("stability_score", metrics.stability_score)
    }));
    cases.push(Case::new("unchanged payload serialize", || {
        let out = serde_json::to_vec(&unchanged).expect("serialize");
        std::hint::black_box(&out);
        Sample::default().counter("payload_bytes", out.len() as u64)
    }));

    let rows = interleave(cases, opts.samples(7), opts.warmup(1));
    report.note(
        "fixtures generated in process: 5k/30k/100k mainline with 3-commit side branches plus \
         a 20-branch tangled 5k fixture stressing palette exhaustion and column reuse"
            .to_string(),
    );
    report.extend(rows);
    report.finish();
}
