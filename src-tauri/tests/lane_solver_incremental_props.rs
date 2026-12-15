//! Property-based tests (`proptest`) for `LaneSolver::solve_incremental`.
//!
//! Exercises randomized sequences of prefix prepends (linear, forks, merges,
//! octopus merges, mainline extensions), window truncations, rebases, amends,
//! and mainline anchor switches, asserting that:
//! - Every parent edge is drawn accurately (or dangling when out of window).
//! - No two nodes share a cell and `active_lanes` is strictly ascending.
//! - The pinned mainline trunk stays on `MAINLINE_COLUMN` (0) and
//!   `MAINLINE_COLOR` (0), with no non-mainline commit on column 0.
//! - Pure prefix prepends with compatible mainline yield 0.00% suffix churn.
//! - Layout is deterministic for identical `(prev_state, commits, hint)`.

#[path = "../src/test_support/env.rs"]
mod hermetic_env;

use proptest::prelude::*;
use std::collections::HashMap;
use waylode_lib::graph::{
    mainline_chain_ids, LaneSolver, MainlineHint, RawCommitNode, SolvedGraphState, VisualCommitRow,
    MAINLINE_COLOR, MAINLINE_COLUMN, UNKNOWN_PARENT,
};

#[derive(Debug, Clone)]
enum GraphOp {
    /// Prepend `count` new commits (each choosing parents from existing or
    /// earlier-prepended commits), optionally extending the mainline.
    Prepend {
        count: usize,
        extend_mainline: bool,
        truncate_to: Option<usize>,
        seed: u64,
    },
    /// Rewrite/amend a commit in the middle of the window (triggers fallback).
    Amend { seed: u64 },
    /// Rebase/drop a prefix and insert new commits (triggers fallback).
    Rebase {
        drop_count: usize,
        add_count: usize,
        seed: u64,
    },
    /// Switch the mainline hint to another commit in the window.
    SwitchMainline { seed: u64 },
}

fn lcg(state: &mut u64) -> u64 {
    *state = state
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    *state
}

fn make_commit(id: String, parents: Vec<String>, ts: i64) -> RawCommitNode {
    RawCommitNode {
        summary: format!("commit {id}"),
        id,
        parent_ids: parents,
        timestamp: ts,
        author_name: "Prop Tester".to_string(),
        author_email: "prop@example.com".to_string(),
    }
}

fn build_initial_dag(node_count: usize, mut rng: u64) -> Vec<RawCommitNode> {
    let mut commits = Vec::with_capacity(node_count);
    for i in 0..node_count {
        let later = node_count - i - 1;
        let parent_count = if later == 0 {
            0
        } else {
            match lcg(&mut rng) % 100 {
                0..=8 => 0,
                9..=75 => 1,
                76..=92 => 2,
                _ => (3 + (lcg(&mut rng) % 3) as usize).min(later),
            }
            .min(later)
        };
        let mut picks = Vec::with_capacity(parent_count);
        while picks.len() < parent_count {
            let cand = i + 1 + (lcg(&mut rng) as usize % later);
            if !picks.contains(&cand) {
                picks.push(cand);
            }
        }
        let mut parent_ids: Vec<String> = picks.into_iter().map(|p| format!("init_{p}")).collect();
        if !parent_ids.is_empty() && lcg(&mut rng) % 100 < 4 {
            parent_ids[0] = UNKNOWN_PARENT.to_string();
        }
        commits.push(make_commit(
            format!("init_{i}"),
            parent_ids,
            10_000 - i as i64,
        ));
    }
    commits
}

fn assert_layout_invariants(
    commits: &[RawCommitNode],
    rows: &[VisualCommitRow],
    hint: &MainlineHint,
    palette_size: u32,
) {
    assert_eq!(rows.len(), commits.len());
    if commits.is_empty() {
        return;
    }

    let expected_ml: Vec<String> = mainline_chain_ids(commits, hint);
    let actual_ml: Vec<String> = rows
        .iter()
        .filter(|r| r.is_mainline)
        .map(|r| r.id.clone())
        .collect();
    assert_eq!(
        actual_ml, expected_ml,
        "mainline chain diverged from expected first-parent chain"
    );

    let mut id_to_row: HashMap<&str, usize> = HashMap::with_capacity(commits.len());
    for (i, c) in commits.iter().enumerate() {
        if !c.id.is_empty() {
            id_to_row.entry(c.id.as_str()).or_insert(i);
        }
    }

    for (i, row) in rows.iter().enumerate() {
        assert_eq!(row.id, commits[i].id);
        assert_eq!(row.parent_ids, commits[i].parent_ids);
        assert_eq!(row.connections.len(), commits[i].parent_ids.len());
        assert_eq!(row.is_merge, commits[i].parent_ids.len() > 1);
        assert_eq!(row.is_root, commits[i].parent_ids.is_empty());

        // No two nodes share a cell (each row has one node, and active_lanes
        // has no duplicate columns and always includes the row's own lane).
        assert!(
            row.active_lanes.contains(&row.lane),
            "row {i} ({}) lane {} missing from active_lanes {:?}",
            row.id,
            row.lane,
            row.active_lanes
        );
        assert!(
            row.active_lanes.windows(2).all(|w| w[0] < w[1]),
            "row {i} ({}) active_lanes not strictly ascending: {:?}",
            row.id,
            row.active_lanes
        );
        assert_eq!(row.active_lanes.len(), row.active_lane_colors.len());
        assert!(row.color_index < palette_size);

        // Trunk stays in lane 0, color 0; no non-mainline node occupies lane 0.
        if row.is_mainline {
            assert_eq!(row.lane, MAINLINE_COLUMN);
            assert_eq!(row.color_index, MAINLINE_COLOR % palette_size);
        } else {
            assert_ne!(
                row.lane, MAINLINE_COLUMN,
                "non-mainline commit {} occupied MAINLINE_COLUMN",
                row.id
            );
        }

        // Every parent edge is drawn accurately or dangling when out of window.
        for (k, conn) in row.connections.iter().enumerate() {
            assert_eq!(conn.from_lane, row.lane);
            assert_eq!(conn.is_merge, k > 0);
            assert!(conn.color_index < palette_size);
            let pid = &commits[i].parent_ids[k];
            if conn.is_dangling {
                assert_eq!(conn.to_row_offset, 1);
                assert_eq!(conn.to_lane, row.lane);
                assert!(
                    pid.is_empty() || id_to_row.get(pid.as_str()).is_none_or(|&r| r <= i),
                    "dangling edge on {} names live parent {}",
                    row.id,
                    pid
                );
            } else {
                let target_idx = i + conn.to_row_offset as usize;
                assert!(
                    target_idx < rows.len(),
                    "edge on {} points past window_end ({} >= {})",
                    row.id,
                    target_idx,
                    rows.len()
                );
                assert_eq!(rows[target_idx].id, *pid);
                assert_eq!(conn.to_lane, rows[target_idx].lane);
            }
        }
    }
}

fn graph_op_strategy() -> impl Strategy<Value = GraphOp> {
    prop_oneof![
        5 => (1usize..=8, any::<bool>(), prop::option::of(10usize..=40), any::<u64>()).prop_map(
            |(count, extend_mainline, truncate_to, seed)| GraphOp::Prepend {
                count,
                extend_mainline,
                truncate_to,
                seed,
            }
        ),
        1 => any::<u64>().prop_map(|seed| GraphOp::Amend { seed }),
        1 => (1usize..=4, 1usize..=4, any::<u64>()).prop_map(|(drop_count, add_count, seed)| {
            GraphOp::Rebase {
                drop_count,
                add_count,
                seed,
            }
        }),
        1 => any::<u64>().prop_map(|seed| GraphOp::SwitchMainline { seed }),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn incremental_solver_preserves_invariants_stability_and_determinism(
        init_len in 8usize..=35,
        init_seed in any::<u64>(),
        palette_size in 3u32..=12,
        ops in prop::collection::vec(graph_op_strategy(), 1..=10),
    ) {
        let mut commits = build_initial_dag(init_len, init_seed);
        let mut hint = MainlineHint {
            branch_tips: vec![commits[0].id.clone()],
            fallback_tip: Some(commits[0].id.clone()),
        };
        let mut solver = LaneSolver::new(palette_size);
        let mut state: SolvedGraphState = solver.solve_with_state(&commits, &hint);
        assert_layout_invariants(&commits, &state.to_visual_rows(), &hint, palette_size);

        let mut next_id: u64 = 0;

        for op in ops {
            let prev_rows = state.to_visual_rows();
            match op {
                GraphOp::Prepend {
                    count,
                    extend_mainline,
                    truncate_to,
                    mut seed,
                } => {
                    let prev_ml_tip = prev_rows
                        .iter()
                        .find(|r| r.is_mainline)
                        .map(|r| r.id.clone());

                    let mut prefix: Vec<RawCommitNode> = Vec::with_capacity(count);
                    let mut current_ml = prev_ml_tip.clone();
                    // Build newest-last then reverse so topological order holds.
                    for step in 0..count {
                        next_id += 1;
                        let id = format!("p_{next_id}");
                        let mut parents = Vec::new();

                        if extend_mainline && step == 0 {
                            if let Some(ml) = current_ml.clone() {
                                parents.push(ml);
                                current_ml = Some(id.clone());
                            }
                        } else if !commits.is_empty() || !prefix.is_empty() {
                            let pool_len = commits.len() + prefix.len();
                            let p_count = match lcg(&mut seed) % 100 {
                                0..=8 => 0,
                                9..=70 => 1,
                                71..=90 => 2,
                                _ => 3,
                            }
                            .min(pool_len);
                            for _ in 0..p_count {
                                let pick = (lcg(&mut seed) as usize) % pool_len;
                                let pid = if pick < prefix.len() {
                                    prefix[pick].id.clone()
                                } else {
                                    commits[pick - prefix.len()].id.clone()
                                };
                                if !parents.contains(&pid) {
                                    parents.push(pid);
                                }
                            }
                        }
                        if parents.len() < 2 && !commits.is_empty() && lcg(&mut seed) % 100 < 20 {
                            let pick = (lcg(&mut seed) as usize) % commits.len();
                            let pid = commits[pick].id.clone();
                            if !parents.contains(&pid) {
                                parents.push(pid);
                            }
                        }
                        prefix.push(make_commit(id, parents, 20_000 + next_id as i64));
                    }
                    prefix.reverse();

                    let mut next_commits = prefix;
                    next_commits.extend(commits.iter().cloned());
                    if let Some(cap) = truncate_to {
                        if cap > count && cap < next_commits.len() {
                            next_commits.truncate(cap);
                        }
                    }

                    let mut next_hint = hint.clone();
                    if extend_mainline {
                        if let Some(new_ml) = current_ml {
                            next_hint.branch_tips = vec![new_ml];
                        }
                    }

                    // Check determinism on identical `(prev_state, commits, hint)`.
                    let next_a = solver.solve_incremental(&state, &next_commits, &next_hint);
                    let next_b = solver.solve_incremental(&state, &next_commits, &next_hint);
                    let rows_a = next_a.to_visual_rows();
                    let rows_b = next_b.to_visual_rows();
                    prop_assert_eq!(&rows_a, &rows_b);

                    assert_layout_invariants(&next_commits, &rows_a, &next_hint, palette_size);

                    // If incremental path ran, suffix churn MUST be 0.00%.
                    if next_a.was_incremental() {
                        let overlap = next_commits.len() - count;
                        for j in 0..overlap {
                            prop_assert_eq!(
                                rows_a[count + j].lane,
                                prev_rows[j].lane,
                                "suffix commit {} shifted lane on incremental prepend",
                                prev_rows[j].id
                            );
                        }
                    }

                    commits = next_commits;
                    hint = next_hint;
                    state = next_a;
                }
                GraphOp::Amend { mut seed } => {
                    if commits.is_empty() {
                        continue;
                    }
                    let idx = (lcg(&mut seed) as usize) % commits.len();
                    let mut next_commits = commits.clone();
                    next_commits[idx].summary.push_str(" [amended]");

                    let next_state = solver.solve_incremental(&state, &next_commits, &hint);
                    prop_assert!(!next_state.was_incremental());
                    assert_layout_invariants(
                        &next_commits,
                        &next_state.to_visual_rows(),
                        &hint,
                        palette_size,
                    );
                    commits = next_commits;
                    state = next_state;
                }
                GraphOp::Rebase {
                    drop_count,
                    add_count,
                    mut seed,
                } => {
                    let drop = drop_count.min(commits.len().saturating_sub(1));
                    let suffix = commits[drop..].to_vec();
                    let mut rebuilt = Vec::with_capacity(add_count + suffix.len());
                    for _ in 0..add_count {
                        next_id += 1;
                        let id = format!("rb_{next_id}");
                        let parents = if suffix.is_empty() {
                            Vec::new()
                        } else {
                            let p = (lcg(&mut seed) as usize) % suffix.len();
                            vec![suffix[p].id.clone()]
                        };
                        rebuilt.push(make_commit(id, parents, 30_000 + next_id as i64));
                    }
                    rebuilt.extend(suffix);

                    let next_state = solver.solve_incremental(&state, &rebuilt, &hint);
                    assert_layout_invariants(
                        &rebuilt,
                        &next_state.to_visual_rows(),
                        &hint,
                        palette_size,
                    );
                    commits = rebuilt;
                    state = next_state;
                }
                GraphOp::SwitchMainline { mut seed } => {
                    if commits.is_empty() {
                        continue;
                    }
                    let pick = (lcg(&mut seed) as usize) % commits.len();
                    let next_hint = MainlineHint {
                        branch_tips: vec![commits[pick].id.clone()],
                        fallback_tip: Some(commits[0].id.clone()),
                    };
                    let next_state = solver.solve_incremental(&state, &commits, &next_hint);
                    assert_layout_invariants(
                        &commits,
                        &next_state.to_visual_rows(),
                        &next_hint,
                        palette_size,
                    );
                    hint = next_hint;
                    state = next_state;
                }
            }
        }
    }
}
