//! Integration and property tests for pre-reserved prior-column anchoring
//! (`LayoutAnchorHint`) and `assemble_commit_graph_with_anchors`.

#[path = "../src/test_support/env.rs"]
mod hermetic_env;

use proptest::prelude::*;
use std::collections::{BTreeSet, HashMap};
#[cfg(feature = "gui")]
use waylode_lib::analyzer::CommitFilter;
#[cfg(feature = "gui")]
use waylode_lib::commands::{
    assemble_commit_graph, assemble_commit_graph_with_anchors, GraphNotes,
};
use waylode_lib::graph::{
    LaneSolver, LayoutAnchorHint, MainlineHint, RawCommitNode, VisualCommitRow, MAINLINE_COLOR,
    MAINLINE_COLUMN, UNKNOWN_PARENT,
};

fn make_commit(id: &str, parents: Vec<&str>) -> RawCommitNode {
    RawCommitNode {
        id: id.to_string(),
        parent_ids: parents.into_iter().map(String::from).collect(),
        timestamp: 1000,
        author_name: "Developer".to_string(),
        author_email: "dev@example.com".to_string(),
        summary: format!("Commit {id}"),
    }
}

fn lane_of(rows: &[VisualCommitRow], id: &str) -> u32 {
    rows.iter().find(|r| r.id == id).expect(id).lane
}

fn hint(branch_tips: &[&str], fallback: Option<&str>) -> MainlineHint {
    MainlineHint {
        branch_tips: branch_tips.iter().map(|s| s.to_string()).collect(),
        fallback_tip: fallback.map(String::from),
    }
}

/// Verifies all core layout invariants on any solved output:
/// - every parent edge is emitted and targets the right row and lane;
/// - no two nodes or concurrent segments share a column at the same row;
/// - mainline stays exclusively on column 0 and color 0;
/// - all colors are within `0..palette_size`.
fn assert_layout_invariants(
    commits: &[RawCommitNode],
    rows: &[VisualCommitRow],
    palette_size: u32,
) {
    assert_eq!(rows.len(), commits.len());
    let mut first_row_of: HashMap<&str, usize> = HashMap::new();
    for (i, c) in commits.iter().enumerate() {
        if !c.id.is_empty() {
            first_row_of.entry(c.id.as_str()).or_insert(i);
        }
    }

    // Track per-row node occupancy to verify no two nodes share a cell and
    // active_lanes matches the node's own lane.
    for (i, (commit, row)) in commits.iter().zip(rows.iter()).enumerate() {
        assert_eq!(row.id, commit.id);
        assert!(
            row.color_index < palette_size,
            "row {i} color {} >= palette {palette_size}",
            row.color_index
        );
        assert_eq!(row.active_lanes.len(), row.active_lane_colors.len());
        assert!(
            row.active_lanes.windows(2).all(|w| w[0] < w[1]),
            "active_lanes must be strictly sorted and unique at row {i}"
        );
        assert!(
            row.active_lanes.contains(&row.lane),
            "row {i} lane {} must be in active_lanes {:?}",
            row.lane,
            row.active_lanes
        );

        if row.is_mainline {
            assert_eq!(row.lane, MAINLINE_COLUMN);
            assert_eq!(row.color_index, MAINLINE_COLOR % palette_size);
        } else {
            assert_ne!(
                row.lane, MAINLINE_COLUMN,
                "non-mainline row {i} occupied column 0"
            );
        }

        assert_eq!(
            row.connections.len(),
            commit.parent_ids.len(),
            "row {i} must emit one connection per parent"
        );
        for (k, (parent_id, conn)) in commit
            .parent_ids
            .iter()
            .zip(row.connections.iter())
            .enumerate()
        {
            assert_eq!(conn.from_lane, row.lane);
            assert_eq!(conn.is_merge, k > 0);
            assert!(conn.color_index < palette_size);

            let expected_target = if parent_id.is_empty() {
                None
            } else {
                first_row_of
                    .get(parent_id.as_str())
                    .copied()
                    .filter(|&r| r > i)
            };
            match expected_target {
                None => {
                    assert!(conn.is_dangling, "row {i} parent {k} should be dangling");
                    assert_eq!(conn.to_lane, row.lane);
                }
                Some(target_row) => {
                    assert!(!conn.is_dangling, "row {i} parent {k} should be live");
                    assert_eq!(i + conn.to_row_offset as usize, target_row);
                    assert_eq!(conn.to_lane, rows[target_row].lane);
                }
            }
        }
    }

    // Verify no closing connector column is occupied by an unrelated commit
    // node strictly between its child row and target row.
    for (i, row) in rows.iter().enumerate() {
        for conn in &row.connections {
            if conn.is_dangling || conn.is_merge || conn.from_lane == conn.to_lane {
                continue;
            }
            let target = i + conn.to_row_offset as usize;
            for (j, mid) in rows.iter().enumerate().take(target).skip(i + 1) {
                assert_ne!(
                    mid.lane, conn.from_lane,
                    "row {j} ({}) collided with in-flight closing connector from row {i} on column {}",
                    mid.id, conn.from_lane
                );
            }
        }
    }
}

#[test]
fn empty_anchor_hint_is_bit_for_bit_identical_to_baseline() {
    let commits = vec![
        make_commit("m3", vec!["m2", "f2"]),
        make_commit("f2", vec!["f1"]),
        make_commit("m2", vec!["m1", "g1"]),
        make_commit("g1", vec!["m1"]),
        make_commit("f1", vec!["m1"]),
        make_commit("m1", vec!["m0"]),
        make_commit("m0", vec![]),
    ];
    let ml = hint(&["m3"], None);
    let baseline = LaneSolver::new(12).solve_with_mainline(&commits, &ml);
    let anchored =
        LaneSolver::new(12).solve_with_anchors(&commits, &ml, &LayoutAnchorHint::default());
    assert_eq!(baseline, anchored);
}

#[test]
fn tip_extension_keeps_entire_branch_in_prior_column_and_color() {
    let before_commits = vec![
        make_commit("a1", vec!["m0"]),
        make_commit("b2", vec!["b1"]),
        make_commit("m2", vec!["m1"]),
        make_commit("b1", vec!["m0"]),
        make_commit("m1", vec!["m0"]),
        make_commit("m0", vec![]),
    ];
    let ml = hint(&["m2"], None);
    let before = LaneSolver::new(12).solve_with_mainline(&before_commits, &ml);
    let anchors = LayoutAnchorHint::from_rows(&before);

    let b2_before = before.iter().find(|r| r.id == "b2").unwrap();
    let a1_before = before.iter().find(|r| r.id == "a1").unwrap();

    let after_commits = vec![
        make_commit("b4", vec!["b3"]),
        make_commit("b3", vec!["b2"]),
        make_commit("a1", vec!["m0"]),
        make_commit("b2", vec!["b1"]),
        make_commit("m2", vec!["m1"]),
        make_commit("b1", vec!["m0"]),
        make_commit("m1", vec!["m0"]),
        make_commit("m0", vec![]),
    ];
    let after = LaneSolver::new(12).solve_with_anchors(&after_commits, &ml, &anchors);
    for id in ["b4", "b3", "b2", "b1"] {
        let row = after.iter().find(|r| r.id == id).unwrap();
        assert_eq!(row.lane, b2_before.lane);
        assert_eq!(row.color_index, b2_before.color_index);
    }
    assert_eq!(lane_of(&after, "a1"), a1_before.lane);
    assert_layout_invariants(&after_commits, &after, 12);
}

#[test]
fn overlapping_anchor_conflict_and_rebase_invalidation() {
    let commits = vec![
        make_commit("a", vec!["m0"]),
        make_commit("b", vec!["m0"]),
        make_commit("m1", vec!["m0"]),
        make_commit("m0", vec![]),
    ];
    let mut anchors = LayoutAnchorHint::default();
    anchors.anchors.insert("a".to_string(), (1, 4));
    anchors.anchors.insert("b".to_string(), (1, 4));
    let rows = LaneSolver::new(12).solve_with_anchors(&commits, &hint(&["m1"], None), &anchors);
    assert_eq!(lane_of(&rows, "a"), 1);
    assert_eq!(lane_of(&rows, "b"), 2);
    assert_eq!(rows[0].color_index, 4);
    assert_ne!(rows[1].color_index, 4);
    assert_layout_invariants(&commits, &rows, 12);

    // Rebase invalidation: completely new IDs ignore stale anchors.
    let rebased = vec![
        make_commit("ra", vec!["m1"]),
        make_commit("rb", vec!["m1"]),
        make_commit("m1", vec!["m0"]),
        make_commit("m0", vec![]),
    ];
    let rebased_rows =
        LaneSolver::new(12).solve_with_anchors(&rebased, &hint(&["m1"], None), &anchors);
    let lanes: BTreeSet<u32> = [lane_of(&rebased_rows, "ra"), lane_of(&rebased_rows, "rb")]
        .into_iter()
        .collect();
    assert_eq!(lanes, BTreeSet::from([1, 2]));
    assert_layout_invariants(&rebased, &rebased_rows, 12);
}

#[cfg(feature = "gui")]
#[test]
fn assemble_commit_graph_with_anchors_preserves_existing_lanes() {
    let before_commits = vec![
        make_commit("f1", vec!["m1"]),
        make_commit("g1", vec!["m0"]),
        make_commit("m2", vec!["m1"]),
        make_commit("m1", vec!["m0"]),
        make_commit("m0", vec![]),
    ];
    let before = assemble_commit_graph(
        before_commits.clone(),
        100,
        &CommitFilter::default(),
        Vec::new(),
        Some("main"),
        Some("m2".to_string()),
        GraphNotes::default(),
    );
    let anchors = LayoutAnchorHint::from_rows(&before.rows);

    let mut after_commits = vec![make_commit("new_fork", vec!["m0"])];
    after_commits.extend(before_commits);
    let after = assemble_commit_graph_with_anchors(
        after_commits,
        100,
        &CommitFilter::default(),
        Vec::new(),
        Some("main"),
        Some("m2".to_string()),
        GraphNotes::default(),
        Some(&anchors),
    );
    assert_eq!(lane_of(&after.rows, "f1"), lane_of(&before.rows, "f1"));
    assert_eq!(lane_of(&after.rows, "g1"), lane_of(&before.rows, "g1"));
    assert_eq!(lane_of(&after.rows, "m2"), MAINLINE_COLUMN);
}

fn arb_dag_and_hints(
) -> impl Strategy<Value = (Vec<RawCommitNode>, MainlineHint, LayoutAnchorHint, u32)> {
    (1usize..=50, 1u32..=12).prop_flat_map(|(n, palette)| {
        let parents_strat =
            prop::collection::vec(prop::collection::vec(0usize..=n + 2, 0..=4), n..=n);
        let mainline_idx = prop::option::of(0usize..n);
        let anchor_specs = prop::collection::vec(
            (
                0usize..n + 3,
                prop_oneof![
                    8 => 0u32..16,
                    1 => Just(MAINLINE_COLUMN),
                    1 => Just(u32::MAX),
                ],
                0u32..20,
            ),
            0..=n,
        );
        (parents_strat, mainline_idx, anchor_specs).prop_map(
            move |(raw_parents, ml_idx, raw_anchors)| {
                let mut commits = Vec::with_capacity(n);
                for (i, ps) in raw_parents.into_iter().enumerate() {
                    let mut parent_ids = Vec::new();
                    for p in ps {
                        if p == n {
                            parent_ids.push(UNKNOWN_PARENT.to_string());
                        } else if p == n + 1 {
                            parent_ids.push(format!("ghost_{i}"));
                        } else if p > i && p < n {
                            let pid = format!("c{p}");
                            if !parent_ids.contains(&pid) {
                                parent_ids.push(pid);
                            }
                        }
                    }
                    commits.push(RawCommitNode {
                        id: format!("c{i}"),
                        parent_ids,
                        timestamp: (n - i) as i64,
                        author_name: "Prop".to_string(),
                        author_email: "prop@example.com".to_string(),
                        summary: format!("c{i}"),
                    });
                }
                let ml_hint = MainlineHint {
                    branch_tips: ml_idx.map(|i| vec![format!("c{i}")]).unwrap_or_default(),
                    fallback_tip: None,
                };
                let mut anchor_hint = LayoutAnchorHint::default();
                for (idx, col, color) in raw_anchors {
                    let id = if idx < n {
                        format!("c{idx}")
                    } else {
                        format!("stale_{idx}")
                    };
                    anchor_hint.anchors.insert(id, (col, color));
                }
                (commits, ml_hint, anchor_hint, palette)
            },
        )
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn anchored_layout_preserves_all_dag_invariants_and_determinism(
        (commits, ml_hint, anchor_hint, palette) in arb_dag_and_hints()
    ) {
        let rows1 = LaneSolver::new(palette).solve_with_anchors(
            &commits,
            &ml_hint,
            &anchor_hint,
        );
        let rows2 = LaneSolver::new(palette).solve_with_anchors(
            &commits,
            &ml_hint,
            &anchor_hint,
        );
        prop_assert_eq!(&rows1, &rows2);
        assert_layout_invariants(&commits, &rows1, palette);
    }
}
