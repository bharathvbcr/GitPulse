// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
use std::time::Instant;
use waylode_lib::analyzer::CommitFilter;
use waylode_lib::graph::{
    assemble_commit_graph_with_coarsening, assemble_commit_graph_with_options,
    decode_commit_graph_payload, decode_graph_binary, encode_commit_graph_payload, CoarsenMode,
    CoarsenOptions, CommitGraphPayload, CommitGraphSlice, GraphNotes, LaneHint, RawCommitNode,
    SessionKey, SolvedGraphSession, VisualCommitRow, DEFAULT_VIEWPORT_SLICE_ROWS,
};

const SIZES: [(&str, usize); 3] = [("5k", 5_000), ("30k", 30_000), ("100k", 100_000)];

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

fn assemble_owned(commits: Vec<RawCommitNode>, mode: CoarsenMode) -> CommitGraphPayload {
    let max_commits = commits.len();
    let head_id = commits.first().map(|c| c.id.clone());
    let options = CoarsenOptions {
        mode,
        ..CoarsenOptions::default()
    };
    assemble_commit_graph_with_coarsening(
        commits,
        max_commits,
        &CommitFilter::default(),
        Vec::new(),
        Some("main"),
        head_id,
        GraphNotes::default(),
        &options,
    )
}

fn assemble(commits: &[RawCommitNode], mode: CoarsenMode) -> CommitGraphPayload {
    assemble_owned(commits.to_vec(), mode)
}

fn count_horizontal_crossings(rows: &[VisualCommitRow]) -> u64 {
    let mut crossings = 0u64;
    for (i, row) in rows.iter().enumerate() {
        for conn in &row.connections {
            if conn.is_dangling || conn.from_lane == conn.to_lane {
                continue;
            }
            let lo = conn.from_lane.min(conn.to_lane);
            let hi = conn.from_lane.max(conn.to_lane);
            let check_row = if conn.is_merge {
                i
            } else {
                (i + conn.to_row_offset as usize).min(rows.len() - 1)
            };
            crossings += rows[check_row]
                .active_lanes
                .iter()
                .filter(|&&col| col > lo && col < hi)
                .count() as u64;
        }
    }
    crossings
}

fn count_moved_nodes(before: &[VisualCommitRow], after: &[VisualCommitRow]) -> u64 {
    let prior: HashMap<&str, (u32, u32)> = before
        .iter()
        .map(|r| (r.id.as_str(), (r.lane, r.color_index)))
        .collect();
    after
        .iter()
        .filter(|r| {
            prior
                .get(r.id.as_str())
                .is_some_and(|&(col, color)| col != r.lane || color != r.color_index)
        })
        .count() as u64
}

fn main() {
    let mut report = Report::new("graph_window");
    let opts = &report.opts;

    let fixtures: Vec<(&str, Vec<RawCommitNode>)> = SIZES
        .iter()
        .map(|(label, count)| (*label, history(*count)))
        .collect();
    let payloads: Vec<CommitGraphPayload> = fixtures
        .iter()
        .map(|(_, c)| assemble(c, CoarsenMode::Off))
        .collect();
    let incremented: Vec<(Vec<RawCommitNode>, HashMap<String, LaneHint>)> = fixtures
        .iter()
        .zip(&payloads)
        .map(|((_, commits), payload)| {
            let mut next_commits = Vec::with_capacity(commits.len());
            let new_tip = node(
                commits.len() + 1,
                commits
                    .first()
                    .map(|c| vec![c.id.clone()])
                    .unwrap_or_default(),
            );
            next_commits.push(new_tip);
            next_commits.extend(
                commits
                    .iter()
                    .take(commits.len().saturating_sub(1))
                    .cloned(),
            );
            let hints: HashMap<String, LaneHint> = payload
                .rows
                .iter()
                .map(|r| {
                    (
                        r.id.clone(),
                        LaneHint {
                            column: r.lane,
                            color: r.color_index,
                        },
                    )
                })
                .collect();
            (next_commits, hints)
        })
        .collect();
    let encoded: Vec<Vec<u8>> = payloads.iter().map(encode_commit_graph_payload).collect();
    // Sanity-check full wire parity once before timing.
    let decoded_check = decode_commit_graph_payload(&encoded[0]).expect("decode parity");
    assert_eq!(decoded_check.rows.len(), payloads[0].rows.len());

    let sessions: Vec<SolvedGraphSession> = payloads
        .iter()
        .enumerate()
        .map(|(idx, p)| {
            SolvedGraphSession::new(
                format!("gh-bench-{idx}"),
                SessionKey {
                    repo_path: "/bench/repo".to_string(),
                    view_key: idx as u64,
                    graph_token: None,
                },
                p.rows.clone(),
            )
        })
        .collect();
    let slices: Vec<CommitGraphSlice> = sessions
        .iter()
        .map(|s| s.slice(s.rows.len() / 2, DEFAULT_VIEWPORT_SLICE_ROWS))
        .collect();
    let slice_encoded: Vec<Vec<u8>> = slices
        .iter()
        .map(|s| serde_json::to_vec(s).expect("serialize viewport slice"))
        .collect();
    let coarsened_100k_commits = &fixtures[2].1;
    let coarsened_100k_payload = assemble(coarsened_100k_commits, CoarsenMode::Auto);
    let coarsened_100k_bytes = encode_commit_graph_payload(&coarsened_100k_payload);
    let decoded_coarsened_check =
        decode_commit_graph_payload(&coarsened_100k_bytes).expect("decode coarsened parity");
    assert_eq!(
        decoded_coarsened_check.rows.len(),
        coarsened_100k_payload.rows.len()
    );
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
        handle: None,
        total_rows: None,
        max_lane: None,
    };

    let mut cases: Vec<Case> = Vec::new();
    for (index, (label, commits)) in fixtures.iter().enumerate() {
        let payload = &payloads[index];
        let (next_commits, lane_hints) = &incremented[index];
        let bytes = &encoded[index];
        let session = &sessions[index];
        let slice_bytes = &slice_encoded[index];
        let mid_start = session.rows.len() / 2;
        cases.push(Case::new(format!("assemble {label}"), move || {
            let owned = commits.to_vec();
            let started = Instant::now();
            let payload = assemble_owned(owned, CoarsenMode::Off);
            let elapsed = started.elapsed();
            let connections: usize = payload.rows.iter().map(|r| r.connections.len()).sum();
            let crossings = count_horizontal_crossings(&payload.rows);
            std::hint::black_box(&payload);
            Sample::default()
                .elapsed(elapsed)
                .counter("rows", payload.rows.len() as u64)
                .counter("connections", connections as u64)
                .counter("crossings", crossings)
        }));
        cases.push(Case::new(format!("solve_with_hints {label}"), move || {
            let uncoarsened = CoarsenOptions {
                mode: CoarsenMode::Off,
                ..CoarsenOptions::default()
            };
            let solved = assemble_commit_graph_with_options(
                next_commits.clone(),
                next_commits.len(),
                &CommitFilter::default(),
                Vec::new(),
                Some("main"),
                next_commits.first().map(|c| c.id.clone()),
                GraphNotes::default(),
                lane_hints,
                &uncoarsened,
            );
            let connections: usize = solved.rows.iter().map(|r| r.connections.len()).sum();
            let crossings = count_horizontal_crossings(&solved.rows);
            let nodes_moved = count_moved_nodes(&payload.rows, &solved.rows);
            std::hint::black_box(&solved);
            Sample::default()
                .counter("rows", solved.rows.len() as u64)
                .counter("connections", connections as u64)
                .counter("crossings", crossings)
                .counter("nodes_moved", nodes_moved)
        }));
        cases.push(Case::new(format!("serialize {label}"), move || {
            let out = encode_commit_graph_payload(payload);
            std::hint::black_box(&out);
            Sample::default()
                .counter("rows", payload.rows.len() as u64)
                .counter("payload_bytes", out.len() as u64)
        }));
        cases.push(Case::new(format!("decode {label}"), move || {
            let decoded = decode_graph_binary(bytes).expect("decode");
            std::hint::black_box(&decoded);
            Sample::default().counter("payload_bytes", bytes.len() as u64)
        }));
        cases.push(Case::new(
            format!("viewport_slice serialize {label} (250 rows)"),
            move || {
                let slice = session.slice(mid_start, DEFAULT_VIEWPORT_SLICE_ROWS);
                let out = serde_json::to_vec(&slice).expect("serialize slice");
                std::hint::black_box(&out);
                Sample::default()
                    .counter("rows", slice.rows.len() as u64)
                    .counter("crossing_edges", slice.crossing_edges.len() as u64)
                    .counter("payload_bytes", out.len() as u64)
            },
        ));
        cases.push(Case::new(
            format!("viewport_slice decode {label} (250 rows)"),
            move || {
                let value: serde_json::Value =
                    serde_json::from_slice(slice_bytes).expect("decode slice");
                std::hint::black_box(&value);
                Sample::default()
                    .counter("rows", DEFAULT_VIEWPORT_SLICE_ROWS as u64)
                    .counter("payload_bytes", slice_bytes.len() as u64)
            },
        ));
    }
    cases.push(Case::new("assemble 100k coarsened", || {
        let owned = coarsened_100k_commits.to_vec();
        let started = Instant::now();
        let payload = assemble_owned(owned, CoarsenMode::Auto);
        let elapsed = started.elapsed();
        let connections: usize = payload.rows.iter().map(|r| r.connections.len()).sum();
        std::hint::black_box(&payload);
        Sample::default()
            .elapsed(elapsed)
            .counter("rows", payload.rows.len() as u64)
            .counter("connections", connections as u64)
    }));
    cases.push(Case::new("serialize 100k coarsened", || {
        let out = encode_commit_graph_payload(&coarsened_100k_payload);
        std::hint::black_box(&out);
        Sample::default()
            .counter("rows", coarsened_100k_payload.rows.len() as u64)
            .counter("payload_bytes", out.len() as u64)
    }));
    cases.push(Case::new("decode 100k coarsened", || {
        let decoded = decode_graph_binary(&coarsened_100k_bytes).expect("decode");
        std::hint::black_box(&decoded);
        Sample::default().counter("payload_bytes", coarsened_100k_bytes.len() as u64)
    }));
    cases.push(Case::new("unchanged payload serialize", || {
        let out = encode_commit_graph_payload(&unchanged);
        std::hint::black_box(&out);
        Sample::default().counter("payload_bytes", out.len() as u64)
    }));

    let rows = interleave(cases, opts.samples(7), opts.warmup(1));
    report.note(
        "fixture generated in process: mainline with a 3-commit side branch merged every 12th \
         commit, ~55-character subjects; synthetic, so byte counts belong to this fixture"
            .to_string(),
    );
    report.extend(rows);
    report.finish();
}
