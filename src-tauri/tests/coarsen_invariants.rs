// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Property-based invariant, round-trip parity, and 100k-scale tests for
//! supernode coarsening (`waylode_lib::graph::coarsen`).
//!
//! Verifies on randomized DAGs and 100k-commit fixtures that:
//! 1. Every parent edge in a coarsened graph is drawn live to the exact target
//!    row or marked dangling when outside the window.
//! 2. No two overlapping segments share a column cell (width == peak concurrent
//!    occupancy).
//! 3. The pinned mainline stays straight in `MAINLINE_COLUMN` (lane 0) with
//!    `MAINLINE_COLOR` (0), and the mainline anchor, HEAD, and ref-decorated
//!    commits are never collapsed.
//! 4. Output is 100% deterministic across repeated runs.
//! 5. Expanding all supernodes in a coarsened graph produces the exact same
//!    `VisualCommitRow` sequence and edge structure as an uncoarsened solve.

#[path = "../src/test_support/env.rs"]
mod hermetic_env;

use std::collections::{HashMap, HashSet};
use waylode_lib::analyzer::CommitFilter;
use waylode_lib::commands::{assemble_commit_graph_with_coarsening, GraphNotes};
use waylode_lib::graph::{
    coarsen_history, CoarsenMode, CoarsenOptions, LaneSolver, MainlineHint, RawCommitNode,
    RefDecoration, RefKind, SupernodeKind, VisualCommitRow, MAINLINE_COLOR, MAINLINE_COLUMN,
};

const LCG_MUL: u64 = 6364136223846793005;
const LCG_INC: u64 = 1442695040888963407;

struct Lcg(u64);

impl Lcg {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(LCG_MUL).wrapping_add(LCG_INC);
        self.0
    }

    fn below(&mut self, bound: u64) -> u64 {
        self.next_u64() % bound
    }
}

fn make_node(id: String, parent_ids: Vec<String>, tick: i64) -> RawCommitNode {
    RawCommitNode {
        summary: format!("commit {id}"),
        id,
        parent_ids,
        timestamp: tick,
        author_name: "Fuzz Author".to_string(),
        author_email: "fuzz@example.com".to_string(),
    }
}

/// Generates a randomized topological DAG with a mix of linear runs, merged
/// side branches, and arbitrary merges so both coarsening patterns fire.
fn generate_dag(seed: u64, max_nodes: u64) -> Vec<RawCommitNode> {
    let mut rng = Lcg(seed ^ 0xA5A5_5A5A_1234_5678);
    let target = (20 + rng.below(max_nodes)) as usize;
    let mut commits: Vec<RawCommitNode> = Vec::with_capacity(target);
    let mut next = target;

    while next > 0 && commits.len() < target {
        let roll = rng.below(100);
        if next > 6 && roll < 18 {
            // Merge of a 2..=4 commit side branch returning to `next - (len + 1)`.
            let side_len = (2 + rng.below(3) as usize).min(next - 2);
            let fork = next - side_len - 1;
            commits.push(make_node(
                format!("n{next}"),
                vec![format!("n{fork}"), format!("n{}", next - 1)],
                1_700_000_000 + next as i64,
            ));
            for k in 1..side_len {
                commits.push(make_node(
                    format!("n{}", next - k),
                    vec![format!("n{}", next - k - 1)],
                    1_700_000_000 + (next - k) as i64,
                ));
            }
            commits.push(make_node(
                format!("n{}", next - side_len),
                vec![format!("n{fork}")],
                1_700_000_000 + (next - side_len) as i64,
            ));
            next = fork;
        } else if next > 5 && roll < 30 {
            // Arbitrary 2-parent merge into two lower commits.
            let p1 = next - 1;
            let p2 = (next - 2).saturating_sub(rng.below(4.min((next - 2) as u64).max(1)) as usize);
            let parents = if p2 > 0 && p2 != p1 {
                vec![format!("n{p1}"), format!("n{p2}")]
            } else {
                vec![format!("n{p1}")]
            };
            commits.push(make_node(
                format!("n{next}"),
                parents,
                1_700_000_000 + next as i64,
            ));
            next -= 1;
        } else {
            let parents = if next > 1 {
                vec![format!("n{}", next - 1)]
            } else {
                Vec::new()
            };
            commits.push(make_node(
                format!("n{next}"),
                parents,
                1_700_000_000 + next as i64,
            ));
            next -= 1;
        }
    }
    commits
}

/// Synthetic 100k-style history matching `benches/graph_window.rs`: mainline
/// with a 3-commit side branch merged every 12th commit.
fn synthetic_window_history(count: usize) -> Vec<RawCommitNode> {
    let mut commits = Vec::with_capacity(count);
    let mut next = count;
    while next > 0 && commits.len() < count {
        if next > 5 && next.is_multiple_of(12) {
            commits.push(make_node(
                format!("{next:040x}"),
                vec![format!("{:040x}", next - 4), format!("{:040x}", next - 1)],
                1_700_000_000 + next as i64,
            ));
            commits.push(make_node(
                format!("{:040x}", next - 1),
                vec![format!("{:040x}", next - 2)],
                1_700_000_000 + (next - 1) as i64,
            ));
            commits.push(make_node(
                format!("{:040x}", next - 2),
                vec![format!("{:040x}", next - 3)],
                1_700_000_000 + (next - 2) as i64,
            ));
            commits.push(make_node(
                format!("{:040x}", next - 3),
                vec![format!("{:040x}", next - 4)],
                1_700_000_000 + (next - 3) as i64,
            ));
            next -= 4;
        } else {
            let parents = if next > 1 {
                vec![format!("{:040x}", next - 1)]
            } else {
                Vec::new()
            };
            commits.push(make_node(
                format!("{next:040x}"),
                parents,
                1_700_000_000 + next as i64,
            ));
            next -= 1;
        }
    }
    commits.truncate(count);
    commits
}

/// Verifies all 4 core LaneSolver invariants on `rows`:
/// 1. Every parent edge is drawn live to the exact parent row (or dangling when absent).
/// 2. Width == peak concurrent occupancy (no two overlapping segments share a cell).
/// 3. Pinned mainline stays on `MAINLINE_COLUMN` (0) in `MAINLINE_COLOR` (0).
/// 4. Every row's active_lanes / connections / colors are structurally valid.
fn assert_solver_invariants(
    commits: &[RawCommitNode],
    rows: &[VisualCommitRow],
    palette_size: u32,
    label: &str,
) {
    let n = rows.len();
    assert_eq!(n, commits.len(), "{label}: row count mismatch");
    if n == 0 {
        return;
    }

    let mut row_of: HashMap<&str, usize> = HashMap::with_capacity(n);
    for (i, r) in rows.iter().enumerate() {
        row_of.entry(r.id.as_str()).or_insert(i);
    }

    for (i, row) in rows.iter().enumerate() {
        assert_eq!(row.id, commits[i].id, "{label}: row {i} id mismatch");
        assert_eq!(
            row.parent_ids, commits[i].parent_ids,
            "{label}: row {i} parents mismatch"
        );
        assert_eq!(
            row.connections.len(),
            row.parent_ids.len(),
            "{label}: row {i} connection count"
        );
        assert!(
            row.active_lanes.contains(&row.lane),
            "{label}: row {i} lane not in active_lanes"
        );
        assert!(
            row.active_lanes.windows(2).all(|w| w[0] < w[1]),
            "{label}: row {i} active_lanes not strictly ascending"
        );
        assert_eq!(row.active_lanes.len(), row.active_lane_colors.len());
        assert!(row.color_index < palette_size);

        if row.is_mainline {
            assert_eq!(
                row.lane, MAINLINE_COLUMN,
                "{label}: mainline row {i} left lane 0"
            );
            assert_eq!(
                row.color_index,
                MAINLINE_COLOR % palette_size,
                "{label}: mainline row {i} off color"
            );
        } else {
            assert_ne!(
                row.lane, MAINLINE_COLUMN,
                "{label}: non-mainline row {i} on lane 0"
            );
        }

        for (k, conn) in row.connections.iter().enumerate() {
            assert_eq!(
                conn.from_lane, row.lane,
                "{label}: row {i} conn {k} from_lane"
            );
            assert_eq!(conn.is_merge, k > 0, "{label}: row {i} conn {k} is_merge");
            let pk = &row.parent_ids[k];
            if conn.is_dangling {
                assert!(
                    !matches!(row_of.get(pk.as_str()), Some(&t) if t > i),
                    "{label}: row {i} conn {k} dangling even though parent {pk} is below"
                );
            } else {
                let target = i + conn.to_row_offset as usize;
                assert!(target < n, "{label}: row {i} conn {k} target out of range");
                assert_eq!(
                    rows[target].id, *pk,
                    "{label}: row {i} conn {k} wrong target id"
                );
                assert_eq!(
                    conn.to_lane, rows[target].lane,
                    "{label}: row {i} conn {k} wrong target lane"
                );
            }
        }
    }

    // Width == peak concurrent occupancy (no shared cells, no leaked columns).
    let high_water = rows
        .iter()
        .flat_map(|r| {
            std::iter::once(r.lane)
                .chain(r.active_lanes.iter().copied())
                .chain(r.connections.iter().map(|c| c.to_lane))
        })
        .max()
        .unwrap_or(0);

    let mut occupied: Vec<HashSet<u32>> = rows
        .iter()
        .map(|r| {
            let mut set: HashSet<u32> = r.active_lanes.iter().copied().collect();
            set.insert(r.lane);
            set
        })
        .collect();
    for (i, row) in rows.iter().enumerate() {
        for conn in &row.connections {
            if conn.is_dangling {
                let below = (i + 1).min(n - 1);
                occupied[below].insert(conn.from_lane);
                continue;
            }
            let target = i + conn.to_row_offset as usize;
            let lane = if conn.is_merge {
                conn.to_lane
            } else {
                conn.from_lane
            };
            for slot in occupied.iter_mut().take(target + 1).skip(i) {
                slot.insert(lane);
            }
        }
    }
    for slot in &mut occupied {
        slot.insert(MAINLINE_COLUMN);
    }
    let peak = occupied.iter().map(HashSet::len).max().unwrap_or(0) as u32;
    assert_eq!(
        high_water + 1,
        peak,
        "{label}: width {} != peak concurrent occupancy {}",
        high_water + 1,
        peak
    );
}

#[test]
fn coarsened_randomized_dags_satisfy_all_invariants_and_round_trip() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    const SEEDS: u64 = 160;
    for seed in 10_000..10_000 + SEEDS {
        let commits = generate_dag(seed, 160);
        let mut rng = Lcg(seed ^ 0xBEEF_CAFE_0001);

        // Pick a random HEAD and 0..=4 random ref decorations.
        let head_idx = rng.below(commits.len() as u64) as usize;
        let head_id = commits[head_idx].id.clone();
        let ref_count = rng.below(5) as usize;
        let mut refs = Vec::with_capacity(ref_count);
        for r in 0..ref_count {
            let idx = rng.below(commits.len() as u64) as usize;
            refs.push(RefDecoration {
                name: format!("ref-{r}"),
                kind: if r == 0 { RefKind::Local } else { RefKind::Tag },
                commit_id: commits[idx].id.clone(),
                is_head: idx == head_idx,
                remote: None,
            });
        }

        let hint = MainlineHint {
            branch_tips: refs
                .iter()
                .filter(|r| r.kind == RefKind::Local)
                .map(|r| r.commit_id.clone())
                .collect(),
            fallback_tip: Some(head_id.clone()),
        };

        let opts = CoarsenOptions {
            mode: CoarsenMode::On,
            threshold: 0,
            min_linear_run: 3,
            expanded_span_ids: Vec::new(),
        };

        let coarsened = coarsen_history(&commits, &refs, Some(&head_id), &hint, &opts);
        let again = coarsen_history(&commits, &refs, Some(&head_id), &hint, &opts);
        assert_eq!(
            coarsened, again,
            "seed={seed}: coarsen_history is nondeterministic"
        );

        // Protected commits (HEAD, every RefDecoration) must still exist as rows.
        let surviving_ids: HashSet<&str> =
            coarsened.commits.iter().map(|c| c.id.as_str()).collect();
        assert!(
            surviving_ids.contains(head_id.as_str()),
            "seed={seed}: HEAD was collapsed"
        );
        for r in &refs {
            assert!(
                surviving_ids.contains(r.commit_id.as_str()),
                "seed={seed}: ref-decorated commit {} was collapsed",
                r.commit_id
            );
        }

        // Solve and check all 4 LaneSolver invariants + determinism.
        let rows = LaneSolver::new(12).solve_with_mainline(coarsened.commits.clone(), &hint);
        let rows_again = LaneSolver::new(12).solve_with_mainline(coarsened.commits.clone(), &hint);
        assert_eq!(
            rows, rows_again,
            "seed={seed}: lane solve is nondeterministic"
        );
        assert_solver_invariants(&coarsened.commits, &rows, 12, &format!("seed={seed}"));

        // Round-trip parity: expanding ALL supernodes produces the EXACT same
        // VisualCommitRow sequence and edge structure as an uncoarsened solve.
        let all_span_ids: Vec<String> = coarsened.supernodes.keys().cloned().collect();
        let expand_all_opts = CoarsenOptions {
            mode: CoarsenMode::On,
            threshold: 0,
            min_linear_run: 3,
            expanded_span_ids: all_span_ids,
        };
        let expanded = coarsen_history(&commits, &refs, Some(&head_id), &hint, &expand_all_opts);
        assert_eq!(
            expanded.collapsed_spans, 0,
            "seed={seed}: expanding all spans left {} spans collapsed",
            expanded.collapsed_spans
        );
        let expanded_rows =
            LaneSolver::new(12).solve_with_mainline(expanded.commits.clone(), &hint);
        let baseline_rows = LaneSolver::new(12).solve_with_mainline(commits.clone(), &hint);
        assert_eq!(
            expanded_rows, baseline_rows,
            "seed={seed}: expanding all supernodes diverged from uncoarsened solve"
        );
    }
}

#[test]
fn partial_expansion_materializes_only_selected_span_and_preserves_other_span_ids() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let commits = synthetic_window_history(120);
    let head_id = commits[0].id.clone();
    let opts = CoarsenOptions {
        mode: CoarsenMode::On,
        threshold: 0,
        min_linear_run: 3,
        expanded_span_ids: Vec::new(),
    };
    let payload = assemble_commit_graph_with_coarsening(
        commits.clone(),
        commits.len(),
        &CommitFilter::default(),
        Vec::new(),
        Some("main"),
        Some(head_id.clone()),
        GraphNotes::default(),
        &opts,
    );
    let span_ids: Vec<String> = payload
        .rows
        .iter()
        .filter_map(|r| r.supernode.as_ref().map(|s| s.span_id.clone()))
        .collect();
    assert!(
        span_ids.len() >= 4,
        "expected multiple spans, got {}",
        span_ids.len()
    );
    assert!(
        payload.notices.iter().any(|n| n.contains("Coarsened")),
        "expected coarsening disclosure notice: {:?}",
        payload.notices
    );
    assert!(
        payload.warnings.is_empty(),
        "coarsening must never emit warnings"
    );

    // Expand just the first span and verify all other span IDs remain identical.
    let target = span_ids[0].clone();
    let partial_opts = CoarsenOptions {
        mode: CoarsenMode::On,
        threshold: 0,
        min_linear_run: 3,
        expanded_span_ids: vec![target.clone()],
    };
    let partial = assemble_commit_graph_with_coarsening(
        commits,
        120,
        &CommitFilter::default(),
        Vec::new(),
        Some("main"),
        Some(head_id),
        GraphNotes::default(),
        &partial_opts,
    );
    let remaining_ids: Vec<String> = partial
        .rows
        .iter()
        .filter_map(|r| r.supernode.as_ref().map(|s| s.span_id.clone()))
        .collect();
    assert!(!remaining_ids.contains(&target));
    assert_eq!(remaining_ids, span_ids[1..]);
}

#[test]
fn coarsened_100k_fixture_hits_payload_target_and_satisfies_invariants() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let commits = synthetic_window_history(100_000);
    let head_id = commits[0].id.clone();
    let payload = assemble_commit_graph_with_coarsening(
        commits.clone(),
        commits.len(),
        &CommitFilter::default(),
        Vec::new(),
        Some("main"),
        Some(head_id.clone()),
        GraphNotes::default(),
        &CoarsenOptions::default(),
    );

    // Verify both LinearRun and MergedSideBranch spans were produced.
    let linear_spans = payload
        .rows
        .iter()
        .filter(|r| {
            r.supernode
                .as_ref()
                .is_some_and(|s| s.kind == SupernodeKind::LinearRun)
        })
        .count();
    let branch_spans = payload
        .rows
        .iter()
        .filter(|r| {
            r.supernode
                .as_ref()
                .is_some_and(|s| s.kind == SupernodeKind::MergedSideBranch)
        })
        .count();
    assert!(
        linear_spans > 8_000,
        "expected >8k linear spans, got {linear_spans}"
    );
    assert!(
        branch_spans > 8_000,
        "expected >8k merged branch spans, got {branch_spans}"
    );

    // Payload bytes must be <= 18 MB (down from 52.4 MB baseline).
    let bytes = serde_json::to_vec(&payload).expect("serialize 100k coarsened payload");
    assert!(
        bytes.len() <= 18 * 1024 * 1024,
        "coarsened 100k payload was {} bytes (> 18 MiB)",
        bytes.len()
    );
    assert!(
        payload.notices.iter().any(|n| n.contains("Coarsened")),
        "expected coarsening notice on 100k payload"
    );
    assert!(payload.warnings.is_empty());

    // Trunk stays straight in lane 0 with color 0, and every live edge lands cleanly.
    for (i, row) in payload.rows.iter().enumerate() {
        assert_eq!(row.lane, MAINLINE_COLUMN, "row {i} left mainline lane 0");
        assert_eq!(
            row.color_index, MAINLINE_COLOR,
            "row {i} left mainline color 0"
        );
        for (k, conn) in row.connections.iter().enumerate() {
            assert!(!conn.is_dangling, "row {i} conn {k} unexpectedly dangling");
            let target = i + conn.to_row_offset as usize;
            assert_eq!(payload.rows[target].id, row.parent_ids[k]);
        }
    }
}
