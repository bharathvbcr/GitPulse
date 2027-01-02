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
use std::sync::Arc;
use std::time::Instant;
use waylode_lib::analyzer::CommitFilter;
use waylode_lib::graph::{
    assemble_commit_graph, assemble_commit_graph_full, assemble_commit_graph_full_solved,
    assemble_commit_graph_full_solved_with_condensation, assemble_commit_graph_with_coarsening,
    assemble_commit_graph_with_options, decode_commit_graph_payload, decode_commit_graph_slice,
    decode_graph_binary, encode_commit_graph_payload, encode_commit_graph_slice,
    encode_solved_commit_graph_payload, try_splice_condensed_session, window_key_from_session,
    CoarsenMode, CoarsenOptions, CommitGraphPayload, CommitGraphSlice, GraphNotes, LaneHint,
    LanePolicy, LaneSolver, LinearRunCollapseOptions, MainlineHint, RawCommitNode, RefDecoration,
    RefKind, SessionKey, SessionMetadata, SolvedCommitGraphPayload, SolvedCommitRow,
    SolvedGraphSession, VisualCommitRow, DEFAULT_REF_CAP, DEFAULT_VIEWPORT_SLICE_ROWS,
    MAX_CACHED_GRAPH_BYTES,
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

struct BenchRng(u64);

impl BenchRng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn range(&mut self, upper: usize) -> usize {
        if upper <= 1 {
            return 0;
        }
        (self.next_u64() as usize) % upper
    }
}

/// Deterministic wide 100k-commit multi-branch merge history with
/// `concurrent_branches` active branches, merges, and shared-base deferred closes.
fn wide_merge_history(
    total_commits: usize,
    concurrent_branches: usize,
    seed: u64,
) -> Vec<RawCommitNode> {
    assert!(total_commits > concurrent_branches * 4 + 32);
    let mut rng = BenchRng::new(seed);
    let mut oldest_first: Vec<RawCommitNode> = Vec::with_capacity(total_commits);
    let id_of = |idx: usize| format!("{:040x}", idx + 1);

    oldest_first.push(node(1, Vec::new()));
    let mut main_head = 0usize;
    let mut shared_bases: Vec<usize> = vec![0];
    let mut branch_heads: Vec<usize> = vec![0; concurrent_branches];

    for head in branch_heads.iter_mut() {
        let idx = oldest_first.len();
        oldest_first.push(node(idx + 1, vec![id_of(0)]));
        *head = idx;
    }

    let body_limit = total_commits - (concurrent_branches + 2);
    while oldest_first.len() < body_limit {
        let idx = oldest_first.len();
        let roll = rng.range(100);
        if roll < 12 {
            let parents = if roll < 6 {
                let b = rng.range(concurrent_branches);
                let bh = branch_heads[b];
                if bh != main_head {
                    branch_heads[b] = shared_bases[rng.range(shared_bases.len())];
                    vec![id_of(main_head), id_of(bh)]
                } else {
                    vec![id_of(main_head)]
                }
            } else {
                vec![id_of(main_head)]
            };
            oldest_first.push(node(idx + 1, parents));
            main_head = idx;
            if idx % 2048 < 16 {
                shared_bases.push(main_head);
                if shared_bases.len() > 8 {
                    shared_bases.remove(0);
                }
            }
        } else if roll < 22 {
            let b1 = rng.range(concurrent_branches);
            let b2 = (b1 + 1 + rng.range(concurrent_branches - 1)) % concurrent_branches;
            let p1 = branch_heads[b1];
            let p2 = branch_heads[b2];
            let parents = if p1 != p2 {
                vec![id_of(p1), id_of(p2)]
            } else {
                vec![id_of(p1)]
            };
            oldest_first.push(node(idx + 1, parents));
            branch_heads[b1] = idx;
        } else {
            let b = rng.range(concurrent_branches);
            let p = branch_heads[b];
            oldest_first.push(node(idx + 1, vec![id_of(p)]));
            branch_heads[b] = idx;
        }
    }

    for head in branch_heads.iter_mut() {
        if oldest_first.len() >= total_commits - 1 {
            break;
        }
        let idx = oldest_first.len();
        let p = *head;
        oldest_first.push(node(idx + 1, vec![id_of(p)]));
        *head = idx;
    }
    while oldest_first.len() < total_commits {
        let idx = oldest_first.len();
        oldest_first.push(node(idx + 1, vec![id_of(main_head)]));
        main_head = idx;
    }

    oldest_first.reverse();
    oldest_first
}

/// Deterministic wide 100k-commit shared-base closing burst (`concurrent_closers > 128`)
/// where waves of branches close into shared release base commits.
fn wide_shared_base_closing_history(
    total_commits: usize,
    concurrent_closers: usize,
    seed: u64,
) -> Vec<RawCommitNode> {
    assert!(total_commits > concurrent_closers * 3 + 64);
    let mut rng = BenchRng::new(seed);
    let mut oldest_first: Vec<RawCommitNode> = Vec::with_capacity(total_commits);
    let id_of = |idx: usize| format!("{:040x}", idx + 1_000_000);

    oldest_first.push(node(1_000_000, Vec::new()));
    let mut main_head = 0usize;
    let waves = 4usize;
    let wave_span = (total_commits - concurrent_closers * 2 - 16) / waves;
    let mut active_tips: Vec<usize> = Vec::with_capacity(concurrent_closers);

    for wave in 0..waves {
        let base_idx = oldest_first.len();
        oldest_first.push(node(base_idx + 1_000_000, vec![id_of(main_head)]));
        main_head = base_idx;
        active_tips.clear();
        for _ in 0..concurrent_closers {
            let idx = oldest_first.len();
            oldest_first.push(node(idx + 1_000_000, vec![id_of(base_idx)]));
            active_tips.push(idx);
        }
        let target_len = ((wave + 1) * wave_span).min(total_commits - concurrent_closers - 4);
        while oldest_first.len() < target_len {
            let idx = oldest_first.len();
            if rng.range(100) < 10 {
                let slot = rng.range(active_tips.len());
                let merged = active_tips[slot];
                let parents = if merged != main_head {
                    vec![id_of(main_head), id_of(merged)]
                } else {
                    vec![id_of(main_head)]
                };
                oldest_first.push(node(idx + 1_000_000, parents));
                main_head = idx;
                active_tips[slot] = main_head;
            } else {
                let slot = rng.range(active_tips.len());
                let p = active_tips[slot];
                oldest_first.push(node(idx + 1_000_000, vec![id_of(p)]));
                active_tips[slot] = idx;
            }
        }
    }

    for tip in &mut active_tips {
        if oldest_first.len() >= total_commits - 1 {
            break;
        }
        let idx = oldest_first.len();
        oldest_first.push(node(idx + 1_000_000, vec![id_of(*tip)]));
        *tip = idx;
    }
    while oldest_first.len() < total_commits {
        let idx = oldest_first.len();
        oldest_first.push(node(idx + 1_000_000, vec![id_of(main_head)]));
        main_head = idx;
    }

    oldest_first.reverse();
    oldest_first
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

/// Synthetic wide history with `concurrent_branches` active side branches
/// alongside mainline (`concurrent_branches + 1` concurrent lanes) so
/// `LaneSolver::new(12)` saturates its palette.
fn wide_history(count: usize, concurrent_branches: usize) -> Vec<RawCommitNode> {
    assert!(count > concurrent_branches * 3 + 20);
    let id_for = |row: usize| format!("{:040x}", count - row);
    let mut commits = Vec::with_capacity(count);
    let first_main_after_tips = 1 + concurrent_branches * 2;
    commits.push(node(count, vec![id_for(first_main_after_tips)]));
    for b in 0..concurrent_branches {
        let tip_row = 1 + b * 2;
        let mid_row = tip_row + 1;
        let fork_row = first_main_after_tips + 2 + b;
        commits.push(node(count - tip_row, vec![id_for(mid_row)]));
        commits.push(node(count - mid_row, vec![id_for(fork_row)]));
    }
    for row in first_main_after_tips..count {
        let parents = if row + 1 < count {
            vec![id_for(row + 1)]
        } else {
            Vec::new()
        };
        commits.push(node(count - row, parents));
    }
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

fn assemble_solved_owned(
    commits: Vec<RawCommitNode>,
    mode: CoarsenMode,
) -> SolvedCommitGraphPayload {
    let max_commits = commits.len();
    let head_id = commits.first().map(|c| c.id.clone());
    let options = CoarsenOptions {
        mode,
        ..CoarsenOptions::default()
    };
    assemble_commit_graph_full_solved(
        commits,
        max_commits,
        &CommitFilter::default(),
        Vec::new(),
        Some("main"),
        head_id,
        GraphNotes::default(),
        &HashMap::new(),
        &options,
        &LinearRunCollapseOptions::disabled(),
    )
}

fn assemble_bounded_linear(commits: &[RawCommitNode]) -> CommitGraphPayload {
    let coarsen_off = CoarsenOptions {
        mode: CoarsenMode::Off,
        ..CoarsenOptions::default()
    };
    assemble_commit_graph_full(
        commits.to_vec(),
        commits.len(),
        &CommitFilter::default(),
        Vec::new(),
        Some("main"),
        commits.first().map(|c| c.id.clone()),
        GraphNotes::default(),
        &HashMap::new(),
        &coarsen_off,
        &LinearRunCollapseOptions::enabled(),
    )
}

/// Synthetic multi-worktree/multi-branch fixture with `branch_count` concurrent
/// branches forked from one shared mainline root, capped to `kept_branches`
/// (simulating bounded ref-scope selection of HEAD + mainline + newest refs).
fn multi_branch_fixture(
    branch_count: usize,
    kept_branches: usize,
) -> (Vec<RawCommitNode>, Vec<RefDecoration>) {
    let root_id = format!("{:040x}", 1usize);
    let mut commits = Vec::with_capacity(kept_branches + 1);
    let mut refs = Vec::with_capacity(kept_branches);
    let active = kept_branches.min(branch_count).max(1);
    // Keep mainline + the newest (active - 1) branches.
    for i in 0..active {
        let id = format!("{:040x}", 10_000 + i);
        let name = if i == 0 {
            "main".to_string()
        } else {
            format!("worktree-{i:03}")
        };
        commits.push(node(10_000 + i, vec![root_id.clone()]));
        refs.push(RefDecoration {
            name,
            kind: RefKind::Local,
            commit_id: id,
            is_head: i == 0,
            remote: None,
        });
    }
    commits.push(node(1, Vec::new()));
    (commits, refs)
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
            let lanes = &rows[check_row].active_lanes;
            let start = lanes.partition_point(|&col| col <= lo);
            let end = lanes.partition_point(|&col| col < hi);
            crossings += end.saturating_sub(start) as u64;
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

    let fixtures: Vec<(&str, Vec<RawCommitNode>)> = SIZES
        .iter()
        .map(|(label, count)| (*label, history(*count)))
        .collect();
    let payloads: Vec<CommitGraphPayload> = fixtures
        .iter()
        .map(|(_, c)| assemble(c, CoarsenMode::Off))
        .collect();
    let solved_payloads: Vec<SolvedCommitGraphPayload> = fixtures
        .iter()
        .map(|(_, c)| assemble_solved_owned(c.clone(), CoarsenMode::Off))
        .collect();
    let mainline_hints: Vec<MainlineHint> = fixtures
        .iter()
        .map(|(_, c)| MainlineHint {
            branch_tips: c.first().map(|n| n.id.clone()).into_iter().collect(),
            fallback_tip: c.first().map(|n| n.id.clone()),
        })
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
    let sparse_encoded_check = encode_solved_commit_graph_payload(&solved_payloads[0]);
    assert_eq!(
        sparse_encoded_check, encoded[0],
        "sparse direct binary encoding must match dense encoding byte-for-byte"
    );
    // Sanity-check full wire parity once before timing.
    let decoded_check = decode_commit_graph_payload(&encoded[0]).expect("decode parity");
    assert_eq!(decoded_check.rows.len(), payloads[0].rows.len());

    let sessions: Vec<SolvedGraphSession> = solved_payloads
        .iter()
        .enumerate()
        .map(|(idx, p)| {
            SolvedGraphSession::from_solved_graph(
                format!("gh-bench-{idx}"),
                SessionKey {
                    repo_path: "/bench/repo".to_string(),
                    view_key: idx as u64,
                    graph_token: None,
                },
                p.graph.clone(),
            )
        })
        .collect();
    let dense_row_lane_bytes: Vec<usize> = payloads
        .iter()
        .map(|p| {
            p.rows
                .iter()
                .map(|r| {
                    r.active_lanes.capacity() * std::mem::size_of::<u32>()
                        + r.active_lane_colors.capacity() * std::mem::size_of::<u32>()
                        + 2 * std::mem::size_of::<Vec<u32>>()
                })
                .sum()
        })
        .collect();
    let slices: Vec<CommitGraphSlice> = sessions
        .iter()
        .map(|s| s.slice(s.len() / 2, DEFAULT_VIEWPORT_SLICE_ROWS))
        .collect();
    let slice_json_encoded: Vec<Vec<u8>> = slices
        .iter()
        .map(|s| serde_json::to_vec(s).expect("serialize viewport slice json"))
        .collect();
    let slice_binary_encoded: Vec<Vec<u8>> = slices.iter().map(encode_commit_graph_slice).collect();
    // Sanity-check GPBG binary viewport slice parity once before timing.
    let decoded_slice_check =
        decode_commit_graph_slice(&slice_binary_encoded[0]).expect("decode binary slice parity");
    assert_eq!(decoded_slice_check, slices[0]);
    let coarsened_100k_commits = &fixtures[2].1;
    let coarsened_100k_payload = assemble(coarsened_100k_commits, CoarsenMode::Auto);
    let coarsened_100k_bytes = encode_commit_graph_payload(&coarsened_100k_payload);
    let decoded_coarsened_check =
        decode_commit_graph_payload(&coarsened_100k_bytes).expect("decode coarsened parity");
    assert_eq!(
        decoded_coarsened_check.rows.len(),
        coarsened_100k_payload.rows.len()
    );

    // 100k prefix-only incremental update fixtures (single-tip and multi-tip)
    // paired against full 100k `LaneSolver::solve_with_hints` and a null pair
    // to establish the measurement noise floor.
    let commits_100k = &fixtures[2].1;
    let base_hint_100k = MainlineHint {
        branch_tips: vec![commits_100k[0].id.clone()],
        fallback_tip: None,
    };
    let (base_rows_100k, base_frontier_100k) = LaneSolver::new(8).solve_with_hints_and_frontier(
        commits_100k.clone(),
        &base_hint_100k,
        &HashMap::new(),
    );
    let old_mainline_id_100k = commits_100k[0].id.as_str();
    let base_session_100k = SolvedGraphSession::with_metadata(
        "gh-bench-100k-base".to_string(),
        SessionKey {
            repo_path: "/bench/repo-100k".to_string(),
            view_key: 100_000,
            graph_token: Some("tok-bench-100k".to_string()),
        },
        base_rows_100k,
        SessionMetadata {
            frontier: Some(base_frontier_100k),
            ..SessionMetadata::default()
        },
    );
    let base_session_100k_bytes = base_session_100k.approx_bytes as u64;
    assert!(
        base_session_100k.approx_bytes <= MAX_CACHED_GRAPH_BYTES,
        "100k session ({} bytes) exceeds MAX_CACHED_GRAPH_BYTES ({MAX_CACHED_GRAPH_BYTES})",
        base_session_100k.approx_bytes
    );
    let single_tip_100k = node(commits_100k.len() + 1, vec![commits_100k[0].id.clone()]);
    let single_prefix_100k = vec![single_tip_100k.clone()];
    let single_hint_100k = MainlineHint {
        branch_tips: vec![single_tip_100k.id.clone()],
        fallback_tip: None,
    };
    let multi_main_tip_100k = node(commits_100k.len() + 2, vec![commits_100k[0].id.clone()]);
    let multi_side_tip_100k = node(commits_100k.len() + 3, vec![commits_100k[10].id.clone()]);
    let multi_prefix_100k = vec![multi_side_tip_100k.clone(), multi_main_tip_100k.clone()];
    let multi_hint_100k = MainlineHint {
        branch_tips: vec![multi_main_tip_100k.id.clone()],
        fallback_tip: None,
    };
    let (next_commits_100k, lane_hints_100k) = &incremented[2];

    // 16-lane 100k-commit saturated-palette fixture with `LaneSolver::new(12)`
    // (mainline + 15 concurrent active side branches) paired against full
    // `solve_with_row_hints`.
    let commits_100k_16lane = wide_history(100_000, 15);
    let base_hint_100k_16lane = MainlineHint {
        branch_tips: vec![commits_100k_16lane[0].id.clone()],
        fallback_tip: None,
    };
    let (base_rows_100k_16lane, base_frontier_100k_16lane) = LaneSolver::new(12)
        .solve_with_hints_and_frontier(
            commits_100k_16lane.clone(),
            &base_hint_100k_16lane,
            &HashMap::new(),
        );
    let old_mainline_id_100k_16lane = commits_100k_16lane[0].id.as_str();
    let base_session_100k_16lane = SolvedGraphSession::with_metadata(
        "gh-bench-100k-16lane-base".to_string(),
        SessionKey {
            repo_path: "/bench/repo-100k-16lane".to_string(),
            view_key: 100_016,
            graph_token: Some("tok-bench-100k-16lane".to_string()),
        },
        base_rows_100k_16lane,
        SessionMetadata {
            frontier: Some(base_frontier_100k_16lane),
            ..SessionMetadata::default()
        },
    );
    assert!(
        base_session_100k_16lane.max_lane >= 15,
        "16-lane 100k fixture must saturate 12-color palette (got max_lane={})",
        base_session_100k_16lane.max_lane
    );
    assert!(
        base_session_100k_16lane.approx_bytes <= MAX_CACHED_GRAPH_BYTES,
        "16-lane 100k session ({} bytes) exceeds MAX_CACHED_GRAPH_BYTES ({MAX_CACHED_GRAPH_BYTES})",
        base_session_100k_16lane.approx_bytes
    );
    let base_session_100k_16lane_bytes = base_session_100k_16lane.approx_bytes as u64;
    let single_tip_100k_16lane = node(
        commits_100k_16lane.len() + 1,
        vec![commits_100k_16lane[0].id.clone()],
    );
    let single_prefix_100k_16lane = vec![single_tip_100k_16lane.clone()];
    let single_hint_100k_16lane = MainlineHint {
        branch_tips: vec![single_tip_100k_16lane.id.clone()],
        fallback_tip: None,
    };
    let mut next_commits_100k_16lane = Vec::with_capacity(commits_100k_16lane.len());
    next_commits_100k_16lane.push(single_tip_100k_16lane);
    next_commits_100k_16lane.extend(
        commits_100k_16lane
            .iter()
            .take(commits_100k_16lane.len() - 1)
            .cloned(),
    );

    let bounded_linear_100k = assemble_bounded_linear(commits_100k);
    let bounded_linear_100k_bytes = encode_commit_graph_payload(&bounded_linear_100k);

    // 100-branch worktree width stress fixture: uncapped vs bounded (cap = 32).
    let (branches_100_uncapped, refs_100_uncapped) = multi_branch_fixture(100, 100);
    let (branches_100_bounded, refs_100_bounded) = multi_branch_fixture(100, DEFAULT_REF_CAP);

    // Wide 100k-commit multi-branch merge (64 concurrent branches) and >128-column
    // shared-base closing burst (140 concurrent closers) fixtures.
    let wide_merge_100k = wide_merge_history(100_000, 64, 0x5eed_6400);
    let wide_merge_100k_hint = MainlineHint {
        branch_tips: vec![wide_merge_100k[0].id.clone()],
        fallback_tip: None,
    };
    let wide_merge_100k_base =
        LaneSolver::new(12).solve_with_mainline(wide_merge_100k.clone(), &wide_merge_100k_hint);
    let wide_merge_100k_hints: HashMap<String, LaneHint> = wide_merge_100k_base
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
    let wide_merge_100k_next_tip = node(200_001, vec![wide_merge_100k[0].id.clone()]);
    let wide_merge_100k_next_hint = MainlineHint {
        branch_tips: vec![wide_merge_100k_next_tip.id.clone()],
        fallback_tip: None,
    };
    let mut wide_merge_100k_next = Vec::with_capacity(wide_merge_100k.len());
    wide_merge_100k_next.push(wide_merge_100k_next_tip);
    wide_merge_100k_next.extend(
        wide_merge_100k
            .iter()
            .take(wide_merge_100k.len() - 1)
            .cloned(),
    );

    let wide_close_100k = wide_shared_base_closing_history(100_000, 140, 0x5eed_1400);
    let wide_close_100k_hint = MainlineHint {
        branch_tips: vec![wide_close_100k[0].id.clone()],
        fallback_tip: None,
    };
    let wide_close_100k_base =
        LaneSolver::new(12).solve_with_mainline(wide_close_100k.clone(), &wide_close_100k_hint);
    let wide_close_100k_hints: HashMap<String, LaneHint> = wide_close_100k_base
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
    let wide_close_100k_next_tip = node(2_200_001, vec![wide_close_100k[0].id.clone()]);
    let wide_close_100k_next_hint = MainlineHint {
        branch_tips: vec![wide_close_100k_next_tip.id.clone()],
        fallback_tip: None,
    };
    let mut wide_close_100k_next = Vec::with_capacity(wide_close_100k.len());
    wide_close_100k_next.push(wide_close_100k_next_tip);
    wide_close_100k_next.extend(
        wide_close_100k
            .iter()
            .take(wide_close_100k.len() - 1)
            .cloned(),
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
        provisional: false,
        commit_graph_state: None,
    };

    // Interleaved null A/A pair to establish the host noise floor in nanoseconds.
    let null_commits = &fixtures[0].1;
    let null_hint = &mainline_hints[0];
    let null_cases = vec![
        Case::new("noise_floor null A (5k solve_sparse)", || {
            let solved =
                LaneSolver::new(12).solve_sparse_with_mainline(null_commits.clone(), null_hint);
            std::hint::black_box(&solved);
            Sample::default().counter("rows", solved.rows.len() as u64)
        }),
        Case::new("noise_floor null B (5k solve_sparse)", || {
            let solved =
                LaneSolver::new(12).solve_sparse_with_mainline(null_commits.clone(), null_hint);
            std::hint::black_box(&solved);
            Sample::default().counter("rows", solved.rows.len() as u64)
        }),
    ];
    let null_rows = interleave(null_cases, report.opts.samples(5), report.opts.warmup(1));
    let noise_floor_ns = null_rows[0]
        .min()
        .as_nanos()
        .abs_diff(null_rows[1].min().as_nanos()) as f64;
    report.extend(null_rows);

    let mut cases: Vec<Case> = Vec::new();
    for (index, (label, commits)) in fixtures.iter().enumerate() {
        let payload = &payloads[index];
        let solved_payload = &solved_payloads[index];
        let mainline_hint = &mainline_hints[index];
        let (next_commits, lane_hints) = &incremented[index];
        let bytes = &encoded[index];
        let session = &sessions[index];
        let saved_dense_lane_bytes = dense_row_lane_bytes[index];
        let slice_json_bytes = &slice_json_encoded[index];
        let slice_binary_bytes = &slice_binary_encoded[index];
        let mid_start = session.len() / 2;
        cases.push(Case::new(format!("solve_dense {label}"), move || {
            let owned = commits.to_vec();
            let started = Instant::now();
            let rows = LaneSolver::new(12).solve_with_mainline(owned, mainline_hint);
            let elapsed = started.elapsed();
            std::hint::black_box(&rows);
            Sample::default()
                .elapsed(elapsed)
                .counter("rows", rows.len() as u64)
                .metric("noise_floor_ns", noise_floor_ns)
        }));
        cases.push(Case::new(format!("solve_sparse {label}"), move || {
            let owned = commits.to_vec();
            let started = Instant::now();
            let solved = LaneSolver::new(12).solve_sparse_with_mainline(owned, mainline_hint);
            let elapsed = started.elapsed();
            std::hint::black_box(&solved);
            Sample::default()
                .elapsed(elapsed)
                .counter("rows", solved.rows.len() as u64)
                .counter("segments", solved.segments.len() as u64)
                .metric("noise_floor_ns", noise_floor_ns)
        }));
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
                .metric("noise_floor_ns", noise_floor_ns)
        }));
        cases.push(Case::new(format!("serialize_sparse {label}"), move || {
            let out = encode_solved_commit_graph_payload(solved_payload);
            std::hint::black_box(&out);
            Sample::default()
                .counter("rows", solved_payload.graph.rows.len() as u64)
                .counter("segments", solved_payload.graph.segments.len() as u64)
                .counter("payload_bytes", out.len() as u64)
                .metric("noise_floor_ns", noise_floor_ns)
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
                let out = encode_commit_graph_slice(&slice);
                std::hint::black_box(&out);
                Sample::default()
                    .counter("rows", slice.rows.len() as u64)
                    .counter("crossing_edges", slice.crossing_edges.len() as u64)
                    .counter("payload_bytes", out.len() as u64)
                    .counter("session_approx_bytes", session.approx_bytes as u64)
                    .counter(
                        "dense_approx_bytes_est",
                        (session.approx_bytes + saved_dense_lane_bytes) as u64,
                    )
            },
        ));
        cases.push(Case::new(
            format!("viewport_slice decode {label} (250 rows)"),
            move || {
                let decoded = decode_graph_binary(slice_binary_bytes).expect("decode binary slice");
                std::hint::black_box(&decoded);
                Sample::default()
                    .counter("rows", decoded.row_count as u64)
                    .counter("payload_bytes", slice_binary_bytes.len() as u64)
            },
        ));
        cases.push(Case::new(
            format!("viewport_slice json serialize {label} (250 rows)"),
            move || {
                let slice = session.slice(mid_start, DEFAULT_VIEWPORT_SLICE_ROWS);
                let out = serde_json::to_vec(&slice).expect("serialize slice json");
                std::hint::black_box(&out);
                Sample::default()
                    .counter("rows", slice.rows.len() as u64)
                    .counter("crossing_edges", slice.crossing_edges.len() as u64)
                    .counter("payload_bytes", out.len() as u64)
            },
        ));
        cases.push(Case::new(
            format!("viewport_slice json decode {label} (250 rows)"),
            move || {
                let value: serde_json::Value =
                    serde_json::from_slice(slice_json_bytes).expect("decode slice json");
                std::hint::black_box(&value);
                Sample::default()
                    .counter("rows", DEFAULT_VIEWPORT_SLICE_ROWS as u64)
                    .counter("payload_bytes", slice_json_bytes.len() as u64)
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
    cases.push(Case::new("assemble 100k bounded-linear", move || {
        let payload = assemble_bounded_linear(commits_100k);
        let connections: usize = payload.rows.iter().map(|r| r.connections.len()).sum();
        std::hint::black_box(&payload);
        Sample::default()
            .counter("rows", payload.rows.len() as u64)
            .counter("connections", connections as u64)
    }));
    cases.push(Case::new("serialize 100k bounded-linear", move || {
        let out = encode_commit_graph_payload(&bounded_linear_100k);
        std::hint::black_box(&out);
        Sample::default()
            .counter("rows", bounded_linear_100k.rows.len() as u64)
            .counter("payload_bytes", out.len() as u64)
    }));
    cases.push(Case::new("decode 100k bounded-linear", move || {
        let decoded = decode_graph_binary(&bounded_linear_100k_bytes).expect("decode");
        std::hint::black_box(&decoded);
        Sample::default().counter("payload_bytes", bounded_linear_100k_bytes.len() as u64)
    }));
    cases.push(Case::new("assemble 100-branch uncapped", move || {
        let payload = assemble_commit_graph(
            branches_100_uncapped.clone(),
            branches_100_uncapped.len(),
            &CommitFilter::default(),
            refs_100_uncapped.clone(),
            Some("main"),
            branches_100_uncapped.first().map(|c| c.id.clone()),
            GraphNotes::default(),
        );
        let peak_width = payload.rows.iter().map(|r| r.lane).max().unwrap_or(0) + 1;
        std::hint::black_box(&payload);
        Sample::default()
            .counter("rows", payload.rows.len() as u64)
            .counter("peak_lanes", peak_width as u64)
    }));
    cases.push(Case::new("assemble 100-branch bounded-32", move || {
        let payload = assemble_commit_graph(
            branches_100_bounded.clone(),
            branches_100_bounded.len(),
            &CommitFilter::default(),
            refs_100_bounded.clone(),
            Some("main"),
            branches_100_bounded.first().map(|c| c.id.clone()),
            GraphNotes::default(),
        );
        let peak_width = payload.rows.iter().map(|r| r.lane).max().unwrap_or(0) + 1;
        std::hint::black_box(&payload);
        Sample::default()
            .counter("rows", payload.rows.len() as u64)
            .counter("peak_lanes", peak_width as u64)
    }));
    cases.push(Case::new("unchanged payload serialize", || {
        let out = encode_commit_graph_payload(&unchanged);
        std::hint::black_box(&out);
        Sample::default().counter("payload_bytes", out.len() as u64)
    }));

    // Wide 100k-commit multi-branch merge & >128-column shared-base closing benchmarks.
    let wide_merge_commits_ref = &wide_merge_100k;
    let wide_merge_hint_ref = &wide_merge_100k_hint;
    let wide_merge_base_ref = &wide_merge_100k_base;
    let wide_merge_next_ref = &wide_merge_100k_next;
    let wide_merge_next_hint_ref = &wide_merge_100k_next_hint;
    let wide_merge_hints_ref = &wide_merge_100k_hints;
    cases.push(Case::new(
        "wide 100k 64-branch merge solve_dense",
        move || {
            let owned = wide_merge_commits_ref.clone();
            let started = Instant::now();
            let rows = LaneSolver::new(12).solve_with_mainline(owned, wide_merge_hint_ref);
            let elapsed = started.elapsed();
            let peak_lanes = rows.iter().map(|r| r.lane).max().unwrap_or(0) + 1;
            let crossings = count_horizontal_crossings(&rows);
            std::hint::black_box(&rows);
            Sample::default()
                .elapsed(elapsed)
                .counter("rows", rows.len() as u64)
                .counter("peak_lanes", peak_lanes as u64)
                .counter("crossings", crossings)
        },
    ));
    cases.push(Case::new(
        "wide 100k 64-branch merge solve_with_hints",
        move || {
            let owned = wide_merge_next_ref.clone();
            let started = Instant::now();
            let rows = LaneSolver::new(12).solve_with_hints(
                owned,
                wide_merge_next_hint_ref,
                wide_merge_hints_ref,
            );
            let elapsed = started.elapsed();
            let crossings = count_horizontal_crossings(&rows);
            let nodes_moved = count_moved_nodes(wide_merge_base_ref, &rows);
            std::hint::black_box(&rows);
            Sample::default()
                .elapsed(elapsed)
                .counter("rows", rows.len() as u64)
                .counter("crossings", crossings)
                .counter("nodes_moved", nodes_moved)
        },
    ));

    let wide_close_commits_ref = &wide_close_100k;
    let wide_close_hint_ref = &wide_close_100k_hint;
    let wide_close_base_ref = &wide_close_100k_base;
    let wide_close_next_ref = &wide_close_100k_next;
    let wide_close_next_hint_ref = &wide_close_100k_next_hint;
    let wide_close_hints_ref = &wide_close_100k_hints;
    cases.push(Case::new(
        "wide 100k 140-branch shared-base close solve_dense",
        move || {
            let owned = wide_close_commits_ref.clone();
            let started = Instant::now();
            let rows = LaneSolver::new(12).solve_with_mainline(owned, wide_close_hint_ref);
            let elapsed = started.elapsed();
            let peak_lanes = rows.iter().map(|r| r.lane).max().unwrap_or(0) + 1;
            let crossings = count_horizontal_crossings(&rows);
            std::hint::black_box(&rows);
            Sample::default()
                .elapsed(elapsed)
                .counter("rows", rows.len() as u64)
                .counter("peak_lanes", peak_lanes as u64)
                .counter("crossings", crossings)
        },
    ));
    cases.push(Case::new(
        "wide 100k 140-branch shared-base close solve_with_hints",
        move || {
            let owned = wide_close_next_ref.clone();
            let started = Instant::now();
            let rows = LaneSolver::new(12).solve_with_hints(
                owned,
                wide_close_next_hint_ref,
                wide_close_hints_ref,
            );
            let elapsed = started.elapsed();
            let crossings = count_horizontal_crossings(&rows);
            let nodes_moved = count_moved_nodes(wide_close_base_ref, &rows);
            std::hint::black_box(&rows);
            Sample::default()
                .elapsed(elapsed)
                .counter("rows", rows.len() as u64)
                .counter("crossings", crossings)
                .counter("nodes_moved", nodes_moved)
        },
    ));

    // Interleaved A/B cases for 100k prefix-only incremental updates vs full
    // 100k solves, plus a null pair for the noise floor.
    let session_100k_ref = &base_session_100k;
    let single_prefix_ref = &single_prefix_100k;
    let single_hint_ref = &single_hint_100k;
    let multi_prefix_ref = &multi_prefix_100k;
    let multi_hint_ref = &multi_hint_100k;
    cases.push(Case::new("ab 100k full solve_with_hints", move || {
        let owned = next_commits_100k.clone();
        let started = Instant::now();
        let rows = LaneSolver::new(8).solve_with_hints(owned, single_hint_ref, lane_hints_100k);
        let elapsed = started.elapsed();
        std::hint::black_box(&rows);
        Sample::default()
            .elapsed(elapsed)
            .counter("rows", rows.len() as u64)
            .counter("session_bytes", base_session_100k_bytes)
    }));
    let row_hints_100k: Vec<SolvedCommitRow> = session_100k_ref.iter_rows().cloned().collect();
    let base_session_100k_arc = Arc::new(session_100k_ref.clone());
    let single_refs_100k = vec![RefDecoration {
        name: "main".to_string(),
        commit_id: single_prefix_ref[0].id.clone(),
        kind: RefKind::Local,
        is_head: true,
        remote: None,
    }];
    cases.push(Case::new("ab 100k full solve_with_row_hints", move || {
        let owned = next_commits_100k.clone();
        let started = Instant::now();
        let (rows, _) =
            LaneSolver::new(8).solve_with_row_hints(owned, single_hint_ref, &row_hints_100k);
        let elapsed = started.elapsed();
        std::hint::black_box(&rows);
        Sample::default()
            .elapsed(elapsed)
            .counter("rows", rows.len() as u64)
            .counter("session_bytes", base_session_100k_bytes)
    }));
    let base_for_single = Arc::clone(&base_session_100k_arc);
    cases.push(Case::new("ab 100k prefix-only single-tip", move || {
        let prior = Arc::clone(&base_for_single);
        let started = Instant::now();
        let solved = LaneSolver::new(8)
            .solve_incremental_prefix_session(
                single_prefix_ref,
                &prior,
                commits_100k.len(),
                single_hint_ref,
                Some(old_mainline_id_100k),
                prior.metadata.frontier.as_ref(),
            )
            .expect("single-tip 100k prefix solve converges");
        let converged_at = solved.converged_at_old_row as u64;
        let updated = SolvedGraphSession::apply_incremental_prefix(
            prior,
            "gh-bench-100k-single".to_string(),
            session_100k_ref.key.clone(),
            solved,
            SessionMetadata::default(),
        )
        .unwrap_or_else(|_| panic!("single-tip apply_incremental_prefix"));
        let elapsed = started.elapsed();
        let approx_bytes = updated.approx_bytes as u64;
        std::hint::black_box(&updated);
        Sample::default()
            .elapsed(elapsed)
            .counter("rows", updated.len() as u64)
            .counter("converged_at", converged_at)
            .counter("session_bytes", approx_bytes)
    }));
    let base_for_single_hash = Arc::clone(&base_session_100k_arc);
    let single_refs_for_hash = single_refs_100k.clone();
    cases.push(Case::new(
        "ab 100k prefix-only single-tip + window_hash",
        move || {
            let prior = Arc::clone(&base_for_single_hash);
            let started = Instant::now();
            let solved = LaneSolver::new(8)
                .solve_incremental_prefix_session(
                    single_prefix_ref,
                    &prior,
                    commits_100k.len(),
                    single_hint_ref,
                    Some(old_mainline_id_100k),
                    prior.metadata.frontier.as_ref(),
                )
                .expect("single-tip 100k prefix solve converges");
            let converged_at = solved.converged_at_old_row as u64;
            let updated = SolvedGraphSession::apply_incremental_prefix(
                prior,
                "gh-bench-100k-single-hash".to_string(),
                session_100k_ref.key.clone(),
                solved,
                SessionMetadata::default(),
            )
            .unwrap_or_else(|_| panic!("single-tip apply_incremental_prefix"));
            let window_hash = window_key_from_session(
                &updated,
                &single_refs_for_hash,
                Some("main"),
                Some(single_prefix_ref[0].id.as_str()),
            );
            let elapsed = started.elapsed();
            let approx_bytes = updated.approx_bytes as u64;
            std::hint::black_box((&updated, window_hash));
            Sample::default()
                .elapsed(elapsed)
                .counter("rows", updated.len() as u64)
                .counter("converged_at", converged_at)
                .counter("session_bytes", approx_bytes)
        },
    ));
    let base_for_consecutive = Arc::clone(&base_session_100k_arc);
    cases.push(Case::new(
        "ab 100k 100-consecutive single-tip + window_hash",
        move || {
            let mut cur = Arc::clone(&base_for_consecutive);
            let mut prev_tip = old_mainline_id_100k.to_string();
            let mut worst_step_ns = 0u64;
            let mut last_hash = 0u64;
            let total_started = Instant::now();
            for step in 1..=100usize {
                let next_commit = node(commits_100k.len() + 1000 + step, vec![prev_tip.clone()]);
                let next_tip = next_commit.id.clone();
                let next_hint = MainlineHint {
                    branch_tips: vec![next_tip.clone()],
                    fallback_tip: None,
                };
                let step_refs = [RefDecoration {
                    name: "main".to_string(),
                    commit_id: next_tip.clone(),
                    kind: RefKind::Local,
                    is_head: true,
                    remote: None,
                }];
                let step_started = Instant::now();
                let solved = LaneSolver::new(8)
                    .solve_incremental_prefix_session(
                        std::slice::from_ref(&next_commit),
                        &cur,
                        commits_100k.len(),
                        &next_hint,
                        Some(prev_tip.as_str()),
                        cur.metadata.frontier.as_ref(),
                    )
                    .expect("consecutive 100k prefix solve converges");
                let updated = SolvedGraphSession::apply_incremental_prefix(
                    cur,
                    format!("gh-bench-100k-seq-{step}"),
                    session_100k_ref.key.clone(),
                    solved,
                    SessionMetadata::default(),
                )
                .unwrap_or_else(|_| panic!("consecutive apply_incremental_prefix step {step}"));
                last_hash = window_key_from_session(
                    &updated,
                    &step_refs,
                    Some("main"),
                    Some(next_tip.as_str()),
                );
                let step_ns = step_started.elapsed().as_nanos() as u64;
                worst_step_ns = worst_step_ns.max(step_ns);
                cur = Arc::new(updated);
                prev_tip = next_tip;
            }
            let elapsed = total_started.elapsed();
            let approx_bytes = cur.approx_bytes as u64;
            std::hint::black_box((&cur, last_hash));
            Sample::default()
                .elapsed(elapsed)
                .counter("rows", cur.len() as u64)
                .counter("blocks", cur.block_count() as u64)
                .counter("session_bytes", approx_bytes)
                .metric("worst_step_us", worst_step_ns as f64 / 1_000.0)
        },
    ));
    let base_for_multi = Arc::clone(&base_session_100k_arc);
    cases.push(Case::new("ab 100k prefix-only multi-tip", move || {
        let prior = Arc::clone(&base_for_multi);
        let started = Instant::now();
        let solved = LaneSolver::new(8)
            .solve_incremental_prefix_session(
                multi_prefix_ref,
                &prior,
                commits_100k.len(),
                multi_hint_ref,
                Some(old_mainline_id_100k),
                prior.metadata.frontier.as_ref(),
            )
            .expect("multi-tip 100k prefix solve converges");
        let converged_at = solved.converged_at_old_row as u64;
        let updated = SolvedGraphSession::apply_incremental_prefix(
            prior,
            "gh-bench-100k-multi".to_string(),
            session_100k_ref.key.clone(),
            solved,
            SessionMetadata::default(),
        )
        .unwrap_or_else(|_| panic!("multi-tip apply_incremental_prefix"));
        let elapsed = started.elapsed();
        let approx_bytes = updated.approx_bytes as u64;
        std::hint::black_box(&updated);
        Sample::default()
            .elapsed(elapsed)
            .counter("rows", updated.len() as u64)
            .counter("converged_at", converged_at)
            .counter("session_bytes", approx_bytes)
    }));
    let session_100k_16lane_ref = &base_session_100k_16lane;
    let single_prefix_16lane_ref = &single_prefix_100k_16lane;
    let single_hint_16lane_ref = &single_hint_100k_16lane;
    let next_commits_16lane_ref = &next_commits_100k_16lane;
    let row_hints_100k_16lane: Vec<SolvedCommitRow> =
        session_100k_16lane_ref.iter_rows().cloned().collect();
    let base_session_100k_16lane_arc = Arc::new(session_100k_16lane_ref.clone());
    cases.push(Case::new(
        "ab 100k 16-lane full solve_with_row_hints (palette=12)",
        move || {
            let owned = next_commits_16lane_ref.clone();
            let started = Instant::now();
            let (rows, _) = LaneSolver::new(12).solve_with_row_hints(
                owned,
                single_hint_16lane_ref,
                &row_hints_100k_16lane,
            );
            let elapsed = started.elapsed();
            std::hint::black_box(&rows);
            Sample::default()
                .elapsed(elapsed)
                .counter("rows", rows.len() as u64)
                .counter("session_bytes", base_session_100k_16lane_bytes)
        },
    ));
    let base_for_16lane = Arc::clone(&base_session_100k_16lane_arc);
    let commits_100k_16lane_len = commits_100k_16lane.len();
    cases.push(Case::new(
        "ab 100k 16-lane prefix-only single-tip (palette=12)",
        move || {
            let prior = Arc::clone(&base_for_16lane);
            let started = Instant::now();
            let solved = LaneSolver::new(12)
                .solve_incremental_prefix_session(
                    single_prefix_16lane_ref,
                    &prior,
                    commits_100k_16lane_len,
                    single_hint_16lane_ref,
                    Some(old_mainline_id_100k_16lane),
                    prior.metadata.frontier.as_ref(),
                )
                .expect("16-lane 100k prefix solve must converge under palette saturation");
            let converged_at = solved.converged_at_old_row as u64;
            let updated = SolvedGraphSession::apply_incremental_prefix(
                prior,
                "gh-bench-100k-16lane-inc".to_string(),
                session_100k_16lane_ref.key.clone(),
                solved,
                SessionMetadata::default(),
            )
            .unwrap_or_else(|_| panic!("16-lane apply_incremental_prefix"));
            let viewport = updated.slice(0, DEFAULT_VIEWPORT_SLICE_ROWS);
            let elapsed = started.elapsed();
            let approx_bytes = updated.approx_bytes as u64;
            std::hint::black_box((&updated, &viewport));
            Sample::default()
                .elapsed(elapsed)
                .counter("rows", updated.len() as u64)
                .counter("viewport_rows", viewport.rows.len() as u64)
                .counter("converged_at", converged_at)
                .counter("session_bytes", approx_bytes)
        },
    ));

    // --- 100k coarsened (`CoarsenMode::Auto`) & 100k bounded-linear (`LinearRunCollapseOptions::auto()`) incremental A/B ---
    let base_refs_100k = vec![RefDecoration {
        name: "main".to_string(),
        commit_id: old_mainline_id_100k.to_string(),
        kind: RefKind::Local,
        is_head: true,
        remote: None,
    }];
    let multi_refs_100k = vec![
        RefDecoration {
            name: "main".to_string(),
            commit_id: multi_prefix_ref[0].id.clone(),
            kind: RefKind::Local,
            is_head: true,
            remote: None,
        },
        RefDecoration {
            name: "feature".to_string(),
            commit_id: multi_prefix_ref[1].id.clone(),
            kind: RefKind::Local,
            is_head: false,
            remote: None,
        },
    ];
    let coarsen_auto_opts = CoarsenOptions::default();
    let linear_auto_opts = LinearRunCollapseOptions::auto();
    let coarsen_off_opts = CoarsenOptions {
        mode: CoarsenMode::Off,
        ..CoarsenOptions::default()
    };
    let linear_disabled_opts = LinearRunCollapseOptions::disabled();

    let (
        coarsened_payload_100k,
        coarsened_frontier_100k,
        coarsened_notices_100k,
        coarsened_cond_100k,
    ) = assemble_commit_graph_full_solved_with_condensation(
        commits_100k.clone(),
        commits_100k.len(),
        &CommitFilter::default(),
        base_refs_100k.clone(),
        Some("main"),
        Some(old_mainline_id_100k.to_string()),
        GraphNotes::default(),
        &[] as &[SolvedCommitRow],
        &coarsen_auto_opts,
        &linear_disabled_opts,
        LanePolicy::default(),
    );
    let coarsened_cond_100k = coarsened_cond_100k.expect("100k coarsened condensation info");
    let base_coarsened_100k_arc = Arc::new(SolvedGraphSession::from_solved_graph_with_raw_digests(
        "gh-bench-100k-coarsened-base".to_string(),
        SessionKey {
            repo_path: "/bench/100k-coarsened".to_string(),
            view_key: 100_001,
            graph_token: Some("tok-coarsened-100k".to_string()),
        },
        coarsened_payload_100k.graph,
        SessionMetadata {
            tip_ids: vec![old_mainline_id_100k.to_string()],
            mainline_id: coarsened_payload_100k.mainline_id,
            mainline_name: coarsened_payload_100k.mainline_name,
            has_more: coarsened_payload_100k.has_more,
            pinned_ref_digest: Some(1),
            is_coarsened_or_collapsed: true,
            assembly_notices: coarsened_notices_100k,
            frontier: Some(coarsened_frontier_100k),
            condensation: Some(coarsened_cond_100k.state),
            ..SessionMetadata::default()
        },
        Some((
            coarsened_cond_100k.raw_commits.as_slice(),
            coarsened_cond_100k.emit_raw_indices.as_slice(),
        )),
    ));
    let base_coarsened_100k_bytes = base_coarsened_100k_arc.approx_bytes as u64;

    let (linear_payload_100k, linear_frontier_100k, linear_notices_100k, linear_cond_100k) =
        assemble_commit_graph_full_solved_with_condensation(
            commits_100k.clone(),
            commits_100k.len(),
            &CommitFilter::default(),
            base_refs_100k.clone(),
            Some("main"),
            Some(old_mainline_id_100k.to_string()),
            GraphNotes::default(),
            &[] as &[SolvedCommitRow],
            &coarsen_off_opts,
            &linear_auto_opts,
            LanePolicy::default(),
        );
    let linear_cond_100k = linear_cond_100k.expect("100k linear condensation info");
    let base_linear_100k_arc = Arc::new(SolvedGraphSession::from_solved_graph_with_raw_digests(
        "gh-bench-100k-linear-base".to_string(),
        SessionKey {
            repo_path: "/bench/100k-linear".to_string(),
            view_key: 100_002,
            graph_token: Some("tok-linear-100k".to_string()),
        },
        linear_payload_100k.graph,
        SessionMetadata {
            tip_ids: vec![old_mainline_id_100k.to_string()],
            mainline_id: linear_payload_100k.mainline_id,
            mainline_name: linear_payload_100k.mainline_name,
            has_more: linear_payload_100k.has_more,
            pinned_ref_digest: Some(2),
            is_coarsened_or_collapsed: true,
            assembly_notices: linear_notices_100k,
            frontier: Some(linear_frontier_100k),
            condensation: Some(linear_cond_100k.state),
            ..SessionMetadata::default()
        },
        Some((
            linear_cond_100k.raw_commits.as_slice(),
            linear_cond_100k.emit_raw_indices.as_slice(),
        )),
    ));
    let base_linear_100k_bytes = base_linear_100k_arc.approx_bytes as u64;

    let base_coarsened_single = Arc::clone(&base_coarsened_100k_arc);
    let single_refs_coarsen = single_refs_100k.clone();
    let coarsen_opts_s = coarsen_auto_opts.clone();
    let linear_dis_s = linear_disabled_opts.clone();
    cases.push(Case::new(
        "ab 100k coarsened incremental single-tip + window_hash",
        move || {
            let prior = Arc::clone(&base_coarsened_single);
            let started = Instant::now();
            let updated = try_splice_condensed_session(
                prior,
                "gh-bench-100k-coarsen-single".to_string(),
                base_coarsened_single.key.clone(),
                single_prefix_ref,
                commits_100k.len(),
                &single_refs_coarsen,
                Some(single_prefix_ref[0].id.as_str()),
                single_hint_ref,
                0,
                |id| (id == single_prefix_ref[0].id).then(|| "main".to_string()),
                Some(11),
                vec![single_prefix_ref[0].id.clone()],
                None,
                &coarsen_opts_s,
                &linear_dis_s,
                12,
            )
            .unwrap_or_else(|_| panic!("100k coarsened single-tip splice must succeed"));
            let window_hash = window_key_from_session(
                &updated,
                &single_refs_coarsen,
                Some("main"),
                Some(single_prefix_ref[0].id.as_str()),
            );
            let elapsed = started.elapsed();
            let approx_bytes = updated.approx_bytes as u64;
            let shared_blocks = updated.shared_block_count_with(&base_coarsened_single) as u64;
            std::hint::black_box((&updated, window_hash));
            Sample::default()
                .elapsed(elapsed)
                .counter("rows", updated.len() as u64)
                .counter("shared_blocks", shared_blocks)
                .counter("session_bytes", approx_bytes)
        },
    ));

    let base_coarsened_multi = Arc::clone(&base_coarsened_100k_arc);
    let multi_refs_coarsen = multi_refs_100k.clone();
    let coarsen_opts_m = coarsen_auto_opts.clone();
    let linear_dis_m = linear_disabled_opts.clone();
    cases.push(Case::new(
        "ab 100k coarsened incremental multi-tip + window_hash",
        move || {
            let prior = Arc::clone(&base_coarsened_multi);
            let started = Instant::now();
            let updated = try_splice_condensed_session(
                prior,
                "gh-bench-100k-coarsen-multi".to_string(),
                base_coarsened_multi.key.clone(),
                multi_prefix_ref,
                commits_100k.len(),
                &multi_refs_coarsen,
                Some(multi_prefix_ref[0].id.as_str()),
                multi_hint_ref,
                0,
                |id| (id == multi_prefix_ref[0].id).then(|| "main".to_string()),
                Some(12),
                vec![
                    multi_prefix_ref[0].id.clone(),
                    multi_prefix_ref[1].id.clone(),
                ],
                None,
                &coarsen_opts_m,
                &linear_dis_m,
                12,
            )
            .unwrap_or_else(|_| panic!("100k coarsened multi-tip splice must succeed"));
            let window_hash = window_key_from_session(
                &updated,
                &multi_refs_coarsen,
                Some("main"),
                Some(multi_prefix_ref[0].id.as_str()),
            );
            let elapsed = started.elapsed();
            let approx_bytes = updated.approx_bytes as u64;
            let shared_blocks = updated.shared_block_count_with(&base_coarsened_multi) as u64;
            std::hint::black_box((&updated, window_hash));
            Sample::default()
                .elapsed(elapsed)
                .counter("rows", updated.len() as u64)
                .counter("shared_blocks", shared_blocks)
                .counter("session_bytes", approx_bytes)
        },
    ));

    let base_linear_single = Arc::clone(&base_linear_100k_arc);
    let single_refs_lin = single_refs_100k.clone();
    let coarsen_off_s = coarsen_off_opts.clone();
    let linear_auto_s = linear_auto_opts.clone();
    cases.push(Case::new(
        "ab 100k bounded-linear incremental single-tip + window_hash",
        move || {
            let prior = Arc::clone(&base_linear_single);
            let started = Instant::now();
            let updated = try_splice_condensed_session(
                prior,
                "gh-bench-100k-linear-single".to_string(),
                base_linear_single.key.clone(),
                single_prefix_ref,
                commits_100k.len(),
                &single_refs_lin,
                Some(single_prefix_ref[0].id.as_str()),
                single_hint_ref,
                0,
                |id| (id == single_prefix_ref[0].id).then(|| "main".to_string()),
                Some(21),
                vec![single_prefix_ref[0].id.clone()],
                None,
                &coarsen_off_s,
                &linear_auto_s,
                12,
            )
            .unwrap_or_else(|_| panic!("100k bounded-linear single-tip splice must succeed"));
            let window_hash = window_key_from_session(
                &updated,
                &single_refs_lin,
                Some("main"),
                Some(single_prefix_ref[0].id.as_str()),
            );
            let elapsed = started.elapsed();
            let approx_bytes = updated.approx_bytes as u64;
            let shared_blocks = updated.shared_block_count_with(&base_linear_single) as u64;
            std::hint::black_box((&updated, window_hash));
            Sample::default()
                .elapsed(elapsed)
                .counter("rows", updated.len() as u64)
                .counter("shared_blocks", shared_blocks)
                .counter("session_bytes", approx_bytes)
        },
    ));

    let base_linear_multi = Arc::clone(&base_linear_100k_arc);
    let multi_refs_lin = multi_refs_100k.clone();
    let coarsen_off_m = coarsen_off_opts.clone();
    let linear_auto_m = linear_auto_opts.clone();
    cases.push(Case::new(
        "ab 100k bounded-linear incremental multi-tip + window_hash",
        move || {
            let prior = Arc::clone(&base_linear_multi);
            let started = Instant::now();
            let updated = try_splice_condensed_session(
                prior,
                "gh-bench-100k-linear-multi".to_string(),
                base_linear_multi.key.clone(),
                multi_prefix_ref,
                commits_100k.len(),
                &multi_refs_lin,
                Some(multi_prefix_ref[0].id.as_str()),
                multi_hint_ref,
                0,
                |id| (id == multi_prefix_ref[0].id).then(|| "main".to_string()),
                Some(22),
                vec![
                    multi_prefix_ref[0].id.clone(),
                    multi_prefix_ref[1].id.clone(),
                ],
                None,
                &coarsen_off_m,
                &linear_auto_m,
                12,
            )
            .unwrap_or_else(|_| panic!("100k bounded-linear multi-tip splice must succeed"));
            let window_hash = window_key_from_session(
                &updated,
                &multi_refs_lin,
                Some("main"),
                Some(multi_prefix_ref[0].id.as_str()),
            );
            let elapsed = started.elapsed();
            let approx_bytes = updated.approx_bytes as u64;
            let shared_blocks = updated.shared_block_count_with(&base_linear_multi) as u64;
            std::hint::black_box((&updated, window_hash));
            Sample::default()
                .elapsed(elapsed)
                .counter("rows", updated.len() as u64)
                .counter("shared_blocks", shared_blocks)
                .counter("session_bytes", approx_bytes)
        },
    ));
    let _ = (base_coarsened_100k_bytes, base_linear_100k_bytes);
    for null_label in ["ab 100k prefix-only null-a", "ab 100k prefix-only null-b"] {
        cases.push(Case::new(null_label, move || {
            let started = Instant::now();
            let solved = LaneSolver::new(8)
                .solve_incremental_prefix_session(
                    single_prefix_ref,
                    session_100k_ref,
                    commits_100k.len(),
                    single_hint_ref,
                    Some(old_mainline_id_100k),
                    session_100k_ref.metadata.frontier.as_ref(),
                )
                .expect("null-pair prefix solve converges");
            let elapsed = started.elapsed();
            let converged_at = solved.converged_at_old_row as u64;
            std::hint::black_box(&solved);
            Sample::default()
                .elapsed(elapsed)
                .counter("converged_at", converged_at)
                .counter("session_bytes", base_session_100k_bytes)
        }));
    }

    let rows = interleave(cases, report.opts.samples(7), report.opts.warmup(1));
    if let (Some(null_a), Some(null_b)) = (
        rows.iter().find(|r| r.name == "ab 100k prefix-only null-a"),
        rows.iter().find(|r| r.name == "ab 100k prefix-only null-b"),
    ) {
        let min_a = *null_a.ns.first().unwrap_or(&0) as f64 / 1e6;
        let min_b = *null_b.ns.first().unwrap_or(&0) as f64 / 1e6;
        let spread_a =
            (*null_a.ns.last().unwrap_or(&0) - *null_a.ns.first().unwrap_or(&0)) as f64 / 1e6;
        let spread_b =
            (*null_b.ns.last().unwrap_or(&0) - *null_b.ns.first().unwrap_or(&0)) as f64 / 1e6;
        report.note(format!(
            "100k prefix-only null pair noise floor: |min_a - min_b| = {:.3} ms (min_a={min_a:.3} ms spread={spread_a:.3} ms, min_b={min_b:.3} ms spread={spread_b:.3} ms); 100k session approx_bytes = {} ({:.2} MiB <= {:.0} MiB cap)",
            (min_a - min_b).abs(),
            base_session_100k_bytes,
            base_session_100k_bytes as f64 / (1024.0 * 1024.0),
            MAX_CACHED_GRAPH_BYTES as f64 / (1024.0 * 1024.0),
        ));
    }
    report.note(
        "fixture generated in process: mainline with a 3-commit side branch merged every 12th \
         commit, ~55-character subjects; includes 100k bounded-linear collapse, 100-branch \
         bounded-width (cap 32), and 100k prefix-only incremental A/B vs full solve cases"
            .to_string(),
    );
    report.extend(rows);
    report.finish();
}
