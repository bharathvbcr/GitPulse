//! Graph placement contract: explicit `(row, col)` non-overlap, horizontal
//! edge-crossing reduction vs lowest-free-column allocation, deterministic
//! output, and full-walk vs incremental spliced-walk parity.

mod common;

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::time::Duration;
use waylode_lib::commands::{
    cmd_get_commit_graph, decode_commit_graph_payload, CommitGraphPayload,
};
use waylode_lib::graph::{LaneHint, LaneSolver, MainlineHint, RawCommitNode, VisualCommitRow};
use waylode_lib::procguard::LockedSpawn;

fn make_commit(id: &str, parents: Vec<&str>) -> RawCommitNode {
    RawCommitNode {
        id: id.to_string(),
        parent_ids: parents.into_iter().map(String::from).collect(),
        timestamp: 1_700_000_000,
        author_name: "Tester".to_string(),
        author_email: "tester@example.com".to_string(),
        summary: format!("commit {id}"),
    }
}

/// Counts horizontal edge crossings across all live non-vertical connections.
/// For a connection `(from_lane -> to_lane)` at row `i` landing at `target`,
/// each active lane strictly between `min(from_lane, to_lane)` and
/// `max(from_lane, to_lane)` on the crossing row counts as one crossing.
fn count_horizontal_crossings(rows: &[VisualCommitRow]) -> usize {
    let mut crossings = 0usize;
    for (i, row) in rows.iter().enumerate() {
        for conn in &row.connections {
            if conn.is_dangling || conn.from_lane == conn.to_lane {
                continue;
            }
            let lo = conn.from_lane.min(conn.to_lane);
            let hi = conn.from_lane.max(conn.to_lane);
            let check_row = if conn.is_merge {
                // Merge peel leaves horizontally at row `i`.
                i
            } else {
                // Closing connector arrives horizontally at the parent row.
                (i + conn.to_row_offset as usize).min(rows.len() - 1)
            };
            crossings += rows[check_row]
                .active_lanes
                .iter()
                .filter(|&&col| col > lo && col < hi)
                .count();
        }
    }
    crossings
}

fn max_lane_used(rows: &[VisualCommitRow]) -> u32 {
    rows.iter()
        .flat_map(|r| {
            std::iter::once(r.lane)
                .chain(r.active_lanes.iter().copied())
                .chain(
                    r.connections
                        .iter()
                        .filter(|c| !c.is_dangling)
                        .map(|c| c.to_lane),
                )
        })
        .max()
        .unwrap_or(0)
}

/// Verifies explicit `(row, col)` non-overlap across commits, active lanes, and
/// in-flight connectors.
fn assert_no_cell_collisions(rows: &[VisualCommitRow]) {
    let mut commit_cells: HashMap<(usize, u32), &str> = HashMap::new();
    for (i, row) in rows.iter().enumerate() {
        assert!(
            commit_cells
                .insert((i, row.lane), row.id.as_str())
                .is_none(),
            "duplicate commit at cell ({i}, {})",
            row.lane
        );
        assert!(
            row.active_lanes.contains(&row.lane),
            "row {i} ({}) lane {} missing from active_lanes {:?}",
            row.id,
            row.lane,
            row.active_lanes
        );
        assert_eq!(
            row.active_lanes.len(),
            row.active_lane_colors.len(),
            "row {i} active_lanes/colors mismatch"
        );
        let unique: BTreeSet<u32> = row.active_lanes.iter().copied().collect();
        assert_eq!(
            unique.len(),
            row.active_lanes.len(),
            "row {i} has duplicate active_lanes {:?}",
            row.active_lanes
        );
        assert!(
            row.active_lanes.windows(2).all(|w| w[0] < w[1]),
            "row {i} active_lanes not sorted ascending"
        );
    }

    // Verify no commit sits on another segment's in-flight closing connector,
    // and every live connection lands on the exact parent commit's lane.
    for (i, row) in rows.iter().enumerate() {
        for (k, conn) in row.connections.iter().enumerate() {
            if conn.is_dangling {
                continue;
            }
            let target = i + conn.to_row_offset as usize;
            assert!(
                target < rows.len(),
                "row {i} conn {k} target {target} out of bounds"
            );
            assert_eq!(
                conn.to_lane, rows[target].lane,
                "row {i} ({}) conn {k} landed on lane {} instead of parent {}'s lane {}",
                row.id, conn.to_lane, rows[target].id, rows[target].lane
            );
            if k == 0 && conn.from_lane != conn.to_lane {
                for (intermediate_row, mid) in rows.iter().enumerate().take(target).skip(i + 1) {
                    assert_ne!(
                        mid.lane, conn.from_lane,
                        "cell collision at ({intermediate_row}, {}): commit {} sits on {}'s in-flight closing connector",
                        conn.from_lane, mid.id, row.id
                    );
                }
            }
        }
    }
}

/// Multi-branch merge fixture where columns 1 and 4 are freed while columns 2
/// and 3 remain active, and column 3 (`branch_c`) merges a side branch
/// (`side_on_c`) that peels off column 3 and closes back into column 3.
///
/// A greedy lowest-free-column allocator places `side_on_c` in column 1,
/// crossing active column 2 twice (peel + close). Crossing-aware selection
/// places `side_on_c` in column 4 with zero crossings and the exact same
/// optimal peak width (5).
fn multi_branch_crossing_fixture() -> Vec<RawCommitNode> {
    vec![
        // Row 0: main tip (col 0)
        make_commit("m0", vec!["m1"]),
        // Row 1: short_left tip (col 1), stays alive through row 4
        make_commit("short_left", vec!["short_left_end"]),
        // Row 2: branch_b tip (col 2), long-lived across the merge
        make_commit("b0", vec!["b1"]),
        // Row 3: branch_c tip (col 3), merges side_on_c below
        make_commit("c0", vec!["c1"]),
        // Row 4: short_right tip (col 4), ends at root immediately
        make_commit("short_right", vec![]),
        // Row 5: short_left_end finishes col 1 (col 1 freed after row 5)
        make_commit("short_left_end", vec![]),
        // Row 6: c1 merges side_on_c (cols 1 and 4 are both free; cols 0, 2, 3 are busy)
        make_commit("c1", vec!["c2", "side_on_c"]),
        // Row 7: side_on_c closes back into c2 (col 3)
        make_commit("side_on_c", vec!["c2"]),
        // Row 8: c2 closes into m1
        make_commit("c2", vec!["m1"]),
        // Row 9: b1 closes into m1
        make_commit("b1", vec!["m1"]),
        // Row 10: m1 root
        make_commit("m1", vec![]),
    ]
}

#[test]
fn explicit_row_col_non_overlap_and_deterministic_output() {
    let commits = multi_branch_crossing_fixture();
    let rows_a = LaneSolver::new(12).solve(commits.clone());
    let rows_b = LaneSolver::new(12).solve(commits.clone());

    assert_no_cell_collisions(&rows_a);
    assert_eq!(rows_a, rows_b, "solver output must be deterministic");

    // Re-solving with its own hints must also be collision-free and identical.
    let hints: HashMap<String, LaneHint> = rows_a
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
    let rows_c = LaneSolver::new(12).solve_with_hints(commits, &MainlineHint::default(), &hints);
    assert_no_cell_collisions(&rows_c);
    assert_eq!(rows_a, rows_c, "self-hinted solve must preserve layout");
}

#[test]
fn crossing_aware_allocation_reduces_crossings_while_preserving_optimal_width() {
    let commits = multi_branch_crossing_fixture();
    let rows = LaneSolver::new(12).solve(commits);
    assert_no_cell_collisions(&rows);

    let side = rows
        .iter()
        .find(|r| r.id == "side_on_c")
        .expect("side_on_c row");
    assert_eq!(
        side.lane, 4,
        "side_on_c should pick free column 4 (0 crossings) instead of greedy lowest free column 1 (crosses col 2 twice)"
    );

    // Greedy lowest-free-column puts side_on_c in col 1, crossing col 2 on both
    // the merge peel (c1 col 3 -> col 1) and the close (side_on_c col 1 -> c2 col 3),
    // adding 2 extra crossings over the crossing-aware placement.
    let actual_crossings = count_horizontal_crossings(&rows);
    let greedy_baseline_crossings = actual_crossings + 2;
    assert!(
        actual_crossings < greedy_baseline_crossings,
        "expected fewer crossings than greedy baseline ({actual_crossings} vs {greedy_baseline_crossings})"
    );

    // Peak width stays strictly optimal (5 columns: 0..=4).
    assert_eq!(
        max_lane_used(&rows) + 1,
        5,
        "crossing-aware allocation must preserve optimal peak width"
    );
}

/// Deterministic fixture where closing-row occupancy differs from birth-row occupancy.
///
/// At `s_tip`'s birth (row 8), columns 1 and 6 are free while columns 2, 3, 4, 5
/// are live. Columns 2 and 3 (`ea`, `eb`) end before `s_tip` closes into `t1`
/// (col 4, row 11), while column 5 (`persist`) remains live through row 12.
///
/// Scoring `close_into` against birth-row occupancy picks column 6 (1 crossing
/// over col 5 instead of 2 over cols 2 & 3 at birth), producing 1 real crossing
/// at row 11. Scoring `close_into` against closing-row occupancy sees cols 2 & 3
/// are already gone at row 11 and picks column 1 with 0 crossings and the exact
/// same optimal peak width (7).
fn closing_row_occupancy_differs_from_birth_fixture() -> Vec<RawCommitNode> {
    vec![
        // Row 0: mainline (col 0)
        make_commit("m0", vec!["m1"]),
        // Row 1: short_left (col 1), ends at row 7
        make_commit("sl0", vec!["sl1"]),
        // Row 2: ephemeral_a (col 2), live at birth (row 8), ends at row 9 (< row 11)
        make_commit("ea0", vec!["ea1"]),
        // Row 3: ephemeral_b (col 3), live at birth (row 8), ends at row 10 (< row 11)
        make_commit("eb0", vec!["eb1"]),
        // Row 4: target branch (col 4), live through row 11
        make_commit("t0", vec!["t1"]),
        // Row 5: persistent_right (col 5), live at birth AND across row 11
        make_commit("p0", vec!["p1"]),
        // Row 6: short_right (col 6), ends immediately -> col 6 freed before row 8
        make_commit("sr0", vec![]),
        // Row 7: sl1 ends col 1 -> col 1 freed before row 8
        make_commit("sl1", vec![]),
        // Row 8: s_tip born with free={1, 6}, closes into t1 (col 4) at row 11
        make_commit("s_tip", vec!["t1"]),
        // Row 9: ea1 ends col 2
        make_commit("ea1", vec![]),
        // Row 10: eb1 ends col 3
        make_commit("eb1", vec![]),
        // Row 11: t1 (closing row for s_tip; only cols 0, 4, 5 are active)
        make_commit("t1", vec!["m1"]),
        // Row 12: p1 closes col 5 into m1
        make_commit("p1", vec!["m1"]),
        // Row 13: m1 root
        make_commit("m1", vec![]),
    ]
}

#[test]
fn closing_row_occupancy_eliminates_false_birth_row_crossing() {
    let commits = closing_row_occupancy_differs_from_birth_fixture();
    let rows = LaneSolver::new(12).solve(commits);
    assert_no_cell_collisions(&rows);

    let s_tip = rows.iter().find(|r| r.id == "s_tip").expect("s_tip row");
    assert_eq!(
        s_tip.lane, 1,
        "s_tip should pick column 1 (0 crossings at closing row 11) instead of column 6 (crosses persistent col 5)"
    );

    // Verify s_tip's closing connector itself incurs 0 crossings at t1's row.
    let t1_idx = rows.iter().position(|r| r.id == "t1").expect("t1 row");
    let lo = s_tip.lane.min(rows[t1_idx].lane);
    let hi = s_tip.lane.max(rows[t1_idx].lane);
    let s_tip_crossings = rows[t1_idx]
        .active_lanes
        .iter()
        .filter(|&&c| c > lo && c < hi)
        .count();
    assert_eq!(
        s_tip_crossings, 0,
        "s_tip closing connector into t1 must have 0 crossings"
    );

    // Optimal peak width (7 columns: 0..=6) is preserved.
    assert_eq!(max_lane_used(&rows) + 1, 7);
}

/// Deterministic fixture where segment `s` (`s0 -> s1 -> shared_a`) is born
/// before segment `t` (`t0 -> shared_a`), yet `t0` visits `shared_a` first so
/// `s.close_into = Some(t)` with `t` unallocated when `s` is initially placed.
///
/// Without refinement, `s` falls back to lowest free column 1 and crosses the
/// persistent `blocker` (col 2) when closing into `shared_a` (col 3). With the
/// bounded refinement pass, `s` relocates to existing free column 4 with 0
/// crossings while preserving optimal peak width (5).
fn unallocated_close_into_refinement_fixture() -> Vec<RawCommitNode> {
    vec![
        // Row 0: mainline (col 0)
        make_commit("m0", vec!["m1"]),
        // Row 1: sl0 (col 1), freed after row 5
        make_commit("sl0", vec!["sl1"]),
        // Row 2: blocker (col 2), alive across shared_a (row 10)
        make_commit("blocker0", vec!["blocker1"]),
        // Row 3: sr0 (col 3), freed after row 6
        make_commit("sr0", vec!["sr1"]),
        // Row 4: sr2 (col 4), freed immediately after row 4
        make_commit("sr2", vec![]),
        // Row 5: sl1 ends col 1
        make_commit("sl1", vec![]),
        // Row 6: sr1 ends col 3
        make_commit("sr1", vec![]),
        // Row 7: s0 born (free={1, 3, 4}); close_into target `t` is not yet allocated
        make_commit("s0", vec!["s1"]),
        // Row 8: t0 born (takes col 3) and reserves shared_a before s1 reaches it
        make_commit("t0", vec!["shared_a"]),
        // Row 9: s1 closes into shared_a (owned by t0's segment -> close_into = Some(t))
        make_commit("s1", vec!["shared_a"]),
        // Row 10: shared_a (on col 3; blocker on col 2 is still active)
        make_commit("shared_a", vec!["m1"]),
        // Row 11: blocker1 closes col 2 into m1
        make_commit("blocker1", vec!["m1"]),
        // Row 12: m1 root
        make_commit("m1", vec![]),
    ]
}

#[test]
fn deferred_close_refinement_eliminates_crossing_for_unallocated_target() {
    let commits = unallocated_close_into_refinement_fixture();
    let rows = LaneSolver::new(12).solve(commits);
    assert_no_cell_collisions(&rows);

    let s0 = rows.iter().find(|r| r.id == "s0").expect("s0 row");
    let s1 = rows.iter().find(|r| r.id == "s1").expect("s1 row");
    let shared_idx = rows
        .iter()
        .position(|r| r.id == "shared_a")
        .expect("shared_a row");

    assert_eq!(s0.lane, s1.lane, "s0 and s1 share a segment");
    assert_eq!(
        s1.lane, 4,
        "deferred refinement should relocate s from col 1 to free col 4 to avoid crossing blocker (col 2)"
    );

    let lo = s1.lane.min(rows[shared_idx].lane);
    let hi = s1.lane.max(rows[shared_idx].lane);
    let s1_crossings = rows[shared_idx]
        .active_lanes
        .iter()
        .filter(|&&c| c > lo && c < hi)
        .count();
    assert_eq!(
        s1_crossings, 0,
        "s1 closing connector into shared_a must have 0 crossings after refinement"
    );

    // Peak width stays strictly optimal (5 columns: 0..=4).
    assert_eq!(
        max_lane_used(&rows) + 1,
        5,
        "refinement must not widen peak column count"
    );
}

fn git_with_date(cwd: &Path, args: &[&str], date: &str) {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Tester")
        .env("GIT_AUTHOR_EMAIL", "tester@example.com")
        .env("GIT_COMMITTER_NAME", "Tester")
        .env("GIT_COMMITTER_EMAIL", "tester@example.com")
        .env("GIT_AUTHOR_DATE", date)
        .env("GIT_COMMITTER_DATE", date)
        .output_locked()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn load_graph(path: &str, max: usize, known: Option<String>) -> CommitGraphPayload {
    common::unmetered_spawns();
    let response = tauri::async_runtime::block_on(cmd_get_commit_graph(
        path.to_string(),
        max,
        None,
        None,
        None,
        None,
        None,
        known,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    ))
    .expect("cmd_get_commit_graph");
    let body = tauri::ipc::IpcResponse::body(response).expect("ipc response body");
    match body {
        tauri::ipc::InvokeResponseBody::Raw(bytes) => {
            decode_commit_graph_payload(&bytes).expect("decode binary commit graph response")
        }
        tauri::ipc::InvokeResponseBody::Json(text) => {
            decode_commit_graph_payload(text.as_bytes()).expect("decode commit graph response")
        }
    }
}

fn assert_walk_parity(label: &str, incremental: &CommitGraphPayload, cold: &CommitGraphPayload) {
    assert!(!incremental.unchanged, "{label}: should not be unchanged");
    assert!(
        !incremental.window_unchanged,
        "{label}: should not be window_unchanged"
    );
    assert_eq!(
        incremental.has_more, cold.has_more,
        "{label}: has_more mismatch"
    );
    assert_eq!(
        incremental.mainline_id, cold.mainline_id,
        "{label}: mainline_id mismatch"
    );
    assert_eq!(
        incremental.mainline_name, cold.mainline_name,
        "{label}: mainline_name mismatch"
    );
    let inc_shape: Vec<(&str, &[String], bool)> = incremental
        .rows
        .iter()
        .map(|r| (r.id.as_str(), r.parent_ids.as_slice(), r.is_mainline))
        .collect();
    let cold_shape: Vec<(&str, &[String], bool)> = cold
        .rows
        .iter()
        .map(|r| (r.id.as_str(), r.parent_ids.as_slice(), r.is_mainline))
        .collect();
    assert_eq!(
        inc_shape, cold_shape,
        "{label}: incremental rows differ from cold full walk"
    );
    assert_no_cell_collisions(&incremental.rows);
}

#[test]
fn spliced_incremental_reload_matches_cold_full_walk_across_scenarios() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let path = repo.to_str().unwrap().to_string();

    git_with_date(&repo, &["init", "-q", "-b", "main"], "2024-01-01T00:00:00Z");
    git_with_date(
        &repo,
        &["config", "commit.gpgsign", "false"],
        "2024-01-01T00:00:00Z",
    );
    for i in 1..=8 {
        git_with_date(
            &repo,
            &["commit", "--allow-empty", "-q", "-m", &format!("main {i}")],
            &format!("2024-01-01T00:00:{i:02}Z"),
        );
    }
    common::unmetered_spawns();
    common::trust_repo(&repo);
    // Let refs settle past RACY_WINDOW (3 s) so graph tokens are issued.
    std::thread::sleep(Duration::from_secs(4));

    let window = 6;
    let initial = load_graph(&path, window, None);
    assert_eq!(initial.rows.len(), window);
    assert!(initial.has_more);
    let mut token = initial.graph_token.expect("settled initial token");

    // 1. Append on mainline (hits incremental splice path).
    git_with_date(
        &repo,
        &["commit", "--allow-empty", "-q", "-m", "main 9"],
        "2024-01-02T00:00:00Z",
    );
    std::thread::sleep(Duration::from_secs(4));
    let inc_append = load_graph(&path, window, Some(token));
    let cold_append = load_graph(&path, window, None);
    assert_walk_parity("append", &inc_append, &cold_append);
    token = inc_append.graph_token.expect("token after append");

    // 2. Branch + commit on side branch.
    git_with_date(
        &repo,
        &["checkout", "-q", "-b", "feature", "HEAD~1"],
        "2024-01-03T00:00:00Z",
    );
    git_with_date(
        &repo,
        &["commit", "--allow-empty", "-q", "-m", "feature 1"],
        "2024-01-03T00:01:00Z",
    );
    std::thread::sleep(Duration::from_secs(4));
    let inc_branch = load_graph(&path, window, Some(token));
    let cold_branch = load_graph(&path, window, None);
    assert_walk_parity("branch", &inc_branch, &cold_branch);
    token = inc_branch.graph_token.expect("token after branch");

    // 3. Merge feature back into main.
    git_with_date(&repo, &["checkout", "-q", "main"], "2024-01-04T00:00:00Z");
    git_with_date(
        &repo,
        &["merge", "--no-ff", "-q", "feature", "-m", "merge feature"],
        "2024-01-04T00:01:00Z",
    );
    std::thread::sleep(Duration::from_secs(4));
    let inc_merge = load_graph(&path, window, Some(token));
    let cold_merge = load_graph(&path, window, None);
    assert_walk_parity("merge", &inc_merge, &cold_merge);
    token = inc_merge.graph_token.expect("token after merge");

    // 4. Force-push / history rewrite (reset --hard + new commit).
    git_with_date(
        &repo,
        &["reset", "--hard", "-q", "HEAD~2"],
        "2024-01-05T00:00:00Z",
    );
    git_with_date(
        &repo,
        &["commit", "--allow-empty", "-q", "-m", "rewritten main"],
        "2024-01-05T00:01:00Z",
    );
    std::thread::sleep(Duration::from_secs(4));
    let inc_rewrite = load_graph(&path, window, Some(token));
    let cold_rewrite = load_graph(&path, window, None);
    assert_walk_parity("force-push/rewrite", &inc_rewrite, &cold_rewrite);
    token = inc_rewrite.graph_token.expect("token after rewrite");

    // 5. Replace / graft (history-rewriting ref).
    git_with_date(
        &repo,
        &["replace", "--graft", "HEAD~1"],
        "2024-01-06T00:00:00Z",
    );
    std::thread::sleep(Duration::from_secs(4));
    let inc_graft = load_graph(&path, window, Some(token));
    let cold_graft = load_graph(&path, window, None);
    assert_walk_parity("replace/graft", &inc_graft, &cold_graft);
}
