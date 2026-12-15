//! Unit and integration tests for the `graph_placement` evaluator, three-tier
//! fixture loaders/generators, and ASCII/SVG visual renderer & diff engine.

#[path = "../benches/graph_placement/evaluator.rs"]
mod evaluator;

#[allow(dead_code)]
#[path = "../benches/graph_placement/fixtures.rs"]
mod fixtures;

#[allow(dead_code)]
#[path = "../benches/graph_placement/visual.rs"]
mod visual;

use evaluator::{evaluate_placement, stability_churn};
use fixtures::{generate_many_worktree_history, load_committed_snapshot, parse_dag_snapshot};
use visual::{
    build_layout_snapshot, diff_snapshots, render_ascii, render_diff_ascii, render_diff_svg,
    render_svg, MAX_WINDOW_ROWS,
};
use waylode_lib::graph::{LaneSolver, RawCommitNode, UNKNOWN_PARENT};

fn make_commit(id: &str, parents: &[&str]) -> RawCommitNode {
    RawCommitNode {
        id: id.to_string(),
        parent_ids: parents.iter().map(|p| (*p).to_string()).collect(),
        timestamp: 0,
        author_name: "Test".to_string(),
        author_email: "test@example.com".to_string(),
        summary: format!("commit {id}"),
    }
}

#[test]
fn evaluator_reports_zero_crossings_and_unit_width_for_linear_history() {
    let commits = vec![
        make_commit("c0", &["c1"]),
        make_commit("c1", &["c2"]),
        make_commit("c2", &[]),
    ];
    let rows = LaneSolver::new(12).solve(&commits);
    let m = evaluate_placement(&rows);
    assert_eq!(m.rows, 3);
    assert_eq!(m.crossings, 0);
    assert_eq!(m.total_lanes, 1);
    assert_eq!(m.max_width, 1);
    assert_eq!(m.mean_width_milli, 1000);
    assert_eq!(m.edge_bends, 0);
    assert_eq!(m.edge_length, 2);
    assert_eq!(m.roots, 1);
    assert_eq!(m.merges, 0);
}

#[test]
fn evaluator_detects_bends_width_and_stability_churn() {
    // Diamond merge: m0 merges f1 into c1, both share root r0.
    let commits = vec![
        make_commit("m0", &["c1", "f1"]),
        make_commit("f1", &["r0"]),
        make_commit("c1", &["r0"]),
        make_commit("r0", &[]),
    ];
    let rows = LaneSolver::new(12).solve(&commits);
    let m = evaluate_placement(&rows);
    assert_eq!(m.rows, 4);
    assert_eq!(m.merges, 1);
    assert_eq!(m.roots, 1);
    assert_eq!(m.max_width, 2);
    assert!(m.edge_bends >= 2, "merge peel and branch close should bend");
    assert!(m.edge_length >= 4);

    // Identical layout has zero stability churn.
    assert_eq!(stability_churn(&rows, &rows), 0);

    // Shifting a commit's lane increases stability churn by 1.
    let mut shifted = rows.clone();
    shifted[1].lane += 1;
    assert_eq!(stability_churn(&rows, &shifted), 1);
}

#[test]
fn tier1_committed_real_history_snapshots_load_and_solve() {
    for name in ["gitpulse_real.dag", "tangled_oss.dag"] {
        let commits = load_committed_snapshot(name);
        assert!(
            commits.len() >= 1000,
            "{name} should have at least 1,000 commits"
        );
        let rows = LaneSolver::new(12).solve(&commits);
        let m = evaluate_placement(&rows);
        assert_eq!(m.rows, commits.len() as u64);
        assert!(m.merges > 100, "{name} should have realistic merge density");
        assert!(m.max_width >= 2, "{name} should use multiple lanes");
    }
}

#[test]
fn tier2_synthetic_generator_is_deterministic_and_covers_all_topologies() {
    let (a, stats_a) = generate_many_worktree_history(5_000, 42);
    let (b, stats_b) = generate_many_worktree_history(5_000, 42);
    assert_eq!(a, b, "generator must be bit-for-bit deterministic");
    assert_eq!(stats_a, stats_b);

    assert!(stats_a.octopus_merges > 0, "must include octopus merges");
    assert!(
        stats_a.criss_cross_pairs > 0,
        "must include criss-cross merges"
    );
    assert!(stats_a.orphan_roots > 0, "must include orphan roots");
    assert!(stats_a.grafts > 0, "must include grafts");
    assert!(
        stats_a.shallow_boundaries > 0,
        "must include shallow boundaries"
    );

    let has_shallow = a
        .iter()
        .any(|c| c.parent_ids.iter().any(|p| p == UNKNOWN_PARENT));
    assert!(has_shallow, "shallow boundaries must emit UNKNOWN_PARENT");

    let rows = LaneSolver::new(12).solve(&a);
    let m = evaluate_placement(&rows);
    assert_eq!(m.rows, 5_000);
    assert!(m.dangling > 0);
    assert!(m.roots > 1);
}

#[test]
fn parse_dag_snapshot_handles_comments_roots_and_shallow_boundaries() {
    let text = "\
# comment
c0 c1 c2
c1 _
c2
";
    let commits = parse_dag_snapshot(text);
    assert_eq!(commits.len(), 3);
    assert_eq!(commits[0].parent_ids, vec!["c1", "c2"]);
    assert_eq!(commits[1].parent_ids, vec![UNKNOWN_PARENT]);
    assert!(commits[2].parent_ids.is_empty());
}

#[test]
fn visual_renderer_and_diff_highlight_lane_changes_and_bound_window() {
    let commits = load_committed_snapshot("tangled_oss.dag");
    let rows = LaneSolver::new(12).solve(&commits);

    // Window clamping keeps artifacts bounded even when caller asks for 10,000 rows.
    let snap = build_layout_snapshot("tangled_oss", &rows, 0, 10_000);
    assert_eq!(snap.rows.len(), MAX_WINDOW_ROWS);

    let small_before = build_layout_snapshot("tangled_oss", &rows, 0, 40);
    let ascii = render_ascii(&small_before);
    let svg = render_svg(&small_before);
    assert!(ascii.contains("# Fixture: tangled_oss"));
    assert!(svg.starts_with("<svg "));
    assert!(svg.contains("</svg>"));

    // Identical snapshots produce zero changes.
    let same_diff = diff_snapshots(&small_before, &small_before);
    assert_eq!(same_diff.lane_changes, 0);
    assert_eq!(same_diff.edge_changes, 0);

    // Perturbing a lane produces a readable ASCII diff and side-by-side SVG diff.
    let mut small_after = small_before.clone();
    small_after.rows[5].lane += 1;
    let diff = diff_snapshots(&small_before, &small_after);
    assert_eq!(diff.lane_changes, 1);
    assert_eq!(diff.changed_rows.len(), 1);

    let diff_ascii = render_diff_ascii(&small_before, &small_after, &diff);
    let diff_svg = render_diff_svg(&small_before, &small_after, &diff);
    assert!(diff_ascii.contains("lane L"));
    assert!(diff_ascii.contains("-> L"));
    assert!(diff_svg.contains("Placement Visual Diff: tangled_oss"));
    assert!(diff_svg.contains("BEFORE"));
    assert!(diff_svg.contains("AFTER"));
}
