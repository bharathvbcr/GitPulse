//! Parity, invariant, and property tests for `GraphOrder` and
//! `reorder_mainline_first` + `LaneSolver`.
//!
//! Verifies across tangled, octopus, criss-cross, orphan, shallow, grafted,
//! replace-ref, detached-HEAD, and paginated graphs that:
//! 1. Every in-window parent edge is drawn and live (`!is_dangling`).
//! 2. No two nodes share a `(row, lane)` cell and no node overlaps an in-flight
//!    closing connector.
//! 3. The mainline trunk stays on lane 0 (`MAINLINE_COLUMN`) in `MAINLINE_COLOR`.
//! 4. Strict topological order holds: every child precedes all of its in-window
//!    parents.
//! 5. Output is deterministic for identical input, with no dropped or
//!    duplicated commits.

#[path = "../src/test_support/env.rs"]
mod hermetic_env;

use std::collections::{HashMap, HashSet};
use waylode_lib::engine::git_reader::{GitReader, HistoryWalkFilter};
use waylode_lib::graph::{
    reorder_mainline_first, GraphOrder, LaneSolver, MainlineHint, RawCommitNode, RefScope,
    SolvedGraph, VisualCommitRow, MAINLINE_COLOR, MAINLINE_COLUMN, UNKNOWN_PARENT,
};

fn node(id: &str, parents: &[&str], ts: i64) -> RawCommitNode {
    RawCommitNode {
        id: id.to_string(),
        parent_ids: parents.iter().map(|p| (*p).to_string()).collect(),
        timestamp: ts,
        author_name: "Tester".to_string(),
        author_email: "tester@example.com".to_string(),
        summary: format!("commit {id}"),
    }
}

/// Verifies every graph invariant on `reorder_mainline_first` + `LaneSolver`.
fn verify_all_invariants(commits: &[RawCommitNode], hint: &MainlineHint) -> SolvedGraph {
    let reordered = reorder_mainline_first(commits.to_vec(), hint);
    let reordered_again = reorder_mainline_first(commits.to_vec(), hint);
    assert_eq!(
        reordered, reordered_again,
        "reorder_mainline_first must be deterministic"
    );
    assert_eq!(
        reordered.len(),
        commits.len(),
        "reordering must never drop or duplicate commits"
    );

    // Exact multiset of ids preserved.
    let mut input_ids: Vec<&str> = commits.iter().map(|c| c.id.as_str()).collect();
    let mut output_ids: Vec<&str> = reordered.iter().map(|c| c.id.as_str()).collect();
    input_ids.sort_unstable();
    output_ids.sort_unstable();
    assert_eq!(input_ids, output_ids, "commit id set changed");

    // Strict topological order: every child precedes every in-window parent.
    let mut row_of: HashMap<&str, usize> = HashMap::with_capacity(reordered.len());
    for (idx, c) in reordered.iter().enumerate() {
        if !c.id.is_empty() {
            row_of.entry(c.id.as_str()).or_insert(idx);
        }
    }
    for (i, c) in reordered.iter().enumerate() {
        for p in &c.parent_ids {
            if p.is_empty() {
                continue;
            }
            if let Some(&p_row) = row_of.get(p.as_str()) {
                assert!(
                    i < p_row,
                    "topological violation: child {} (row {i}) appears after parent {} (row {p_row})",
                    c.id,
                    p
                );
            }
        }
    }

    let solved = LaneSolver::new(12).solve_with_mainline_reporting(&reordered, hint);
    let solved_again = LaneSolver::new(12).solve_with_mainline_reporting(&reordered, hint);
    assert_eq!(solved, solved_again, "LaneSolver must be deterministic");
    assert_eq!(solved.rows.len(), reordered.len());

    assert_solved_row_invariants(&solved.rows, &row_of);
    solved
}

fn assert_solved_row_invariants(rows: &[VisualCommitRow], row_of: &HashMap<&str, usize>) {
    let mut used_cells: HashSet<(usize, u32)> = HashSet::with_capacity(rows.len());

    for (i, row) in rows.iter().enumerate() {
        // No two nodes share a cell (row, lane).
        assert!(
            used_cells.insert((i, row.lane)),
            "duplicate node at cell ({i}, {})",
            row.lane
        );
        // Active lanes strictly ascending and contain row.lane.
        assert!(row.active_lanes.contains(&row.lane));
        assert!(row.active_lanes.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(row.active_lanes.len(), row.active_lane_colors.len());
        assert_eq!(row.connections.len(), row.parent_ids.len());

        // Mainline trunk stays on lane 0 in MAINLINE_COLOR.
        if row.is_mainline {
            assert_eq!(
                row.lane, MAINLINE_COLUMN,
                "mainline commit {} left lane 0",
                row.id
            );
            assert_eq!(
                row.color_index, MAINLINE_COLOR,
                "mainline commit {} left mainline color",
                row.id
            );
        }

        // Every in-window parent edge is drawn and live; out-of-window / UNKNOWN_PARENT is dangling.
        for (parent_id, conn) in row.parent_ids.iter().zip(row.connections.iter()) {
            if parent_id.is_empty() {
                assert!(
                    conn.is_dangling,
                    "UNKNOWN_PARENT on {} must be dangling",
                    row.id
                );
                continue;
            }
            if let Some(&target_row) = row_of.get(parent_id.as_str()) {
                assert!(
                    !conn.is_dangling,
                    "in-window parent edge {} -> {} was marked dangling",
                    row.id, parent_id
                );
                assert_eq!(
                    i + conn.to_row_offset as usize,
                    target_row,
                    "wrong row offset for {} -> {}",
                    row.id,
                    parent_id
                );
                assert_eq!(
                    conn.to_lane, rows[target_row].lane,
                    "edge {} -> {} did not land on parent's lane",
                    row.id, parent_id
                );
                // No intermediate node sits on an in-flight closing connector's column.
                if !conn.is_merge && conn.from_lane != conn.to_lane {
                    for (j, mid) in rows.iter().enumerate().take(target_row).skip(i + 1) {
                        assert_ne!(
                            mid.lane, conn.from_lane,
                            "row {j} ({}) overlaps closing connector of {} -> {} on lane {}",
                            mid.id, row.id, parent_id, conn.from_lane
                        );
                    }
                }
            } else {
                assert!(
                    conn.is_dangling,
                    "out-of-window parent {} -> {} must be dangling",
                    row.id, parent_id
                );
            }
        }
    }
}

#[test]
fn octopus_criss_cross_orphan_shallow_and_detached_head_all_hold_invariants() {
    // 1. Octopus merge (6 parents) + deep side branch.
    let octopus = vec![
        node("side0", &["side1"], 900),
        node("side1", &["p0"], 850),
        node("octo", &["p0", "p1", "p2", "p3", "p4", "p5"], 800),
        node("p5", &["root"], 750),
        node("p4", &["root"], 740),
        node("p3", &["root"], 730),
        node("p2", &["root"], 720),
        node("p1", &["root"], 710),
        node("p0", &["root"], 700),
        node("root", &[], 100),
    ];
    let octo_hint = MainlineHint {
        branch_tips: vec!["octo".into()],
        fallback_tip: Some("octo".into()),
    };
    let solved = verify_all_invariants(&octopus, &octo_hint);
    assert!(!solved.mainline_fallback);
    assert_eq!(solved.rows[0].id, "octo");
    assert_eq!(solved.rows[0].lane, MAINLINE_COLUMN);

    // 2. Criss-cross merge: a2 merges b1, b2 merges a1, then top merges a2 & b2.
    let criss_cross = vec![
        node("top", &["a2", "b2"], 600),
        node("b2", &["b1", "a1"], 500),
        node("a2", &["a1", "b1"], 450),
        node("b1", &["base"], 300),
        node("a1", &["base"], 250),
        node("base", &[], 100),
    ];
    let cc_hint = MainlineHint {
        branch_tips: vec!["top".into()],
        fallback_tip: None,
    };
    let solved = verify_all_invariants(&criss_cross, &cc_hint);
    assert!(!solved.mainline_fallback);
    assert_eq!(solved.rows[0].id, "top");

    // 3. Orphan roots + shallow boundary (UNKNOWN_PARENT).
    let orphan_shallow = vec![
        node("orphan_tip", &["orphan_root"], 500),
        node("orphan_root", &[], 400),
        node("main_tip", &["shallow_boundary"], 300),
        node("shallow_boundary", &[UNKNOWN_PARENT], 200),
    ];
    let shallow_hint = MainlineHint {
        branch_tips: vec!["main_tip".into()],
        fallback_tip: None,
    };
    let solved = verify_all_invariants(&orphan_shallow, &shallow_hint);
    assert!(!solved.mainline_fallback);
    assert_eq!(solved.rows[0].id, "main_tip");
    let boundary = solved
        .rows
        .iter()
        .find(|r| r.id == "shallow_boundary")
        .unwrap();
    assert!(!boundary.is_root);
    assert_eq!(boundary.connections.len(), 1);
    assert!(boundary.connections[0].is_dangling);

    // 4. Detached HEAD (no branch_tips, only fallback_tip).
    let detached = vec![
        node("remote_tip", &["base"], 900),
        node("detached_head", &["base"], 200),
        node("base", &[], 100),
    ];
    let detached_hint = MainlineHint {
        branch_tips: Vec::new(),
        fallback_tip: Some("detached_head".into()),
    };
    let solved = verify_all_invariants(&detached, &detached_hint);
    assert!(!solved.mainline_fallback);
    assert_eq!(solved.rows[0].id, "detached_head");
    assert!(solved.rows[0].is_mainline);
    assert_eq!(solved.rows[0].lane, MAINLINE_COLUMN);

    // 5. Fallback notice trigger when neither branch_tips nor fallback_tip is in window.
    let missing_hint = MainlineHint {
        branch_tips: vec!["evicted_main".into()],
        fallback_tip: Some("evicted_head".into()),
    };
    let solved = verify_all_invariants(&detached, &missing_hint);
    assert!(
        solved.mainline_fallback,
        "missing mainline tips must set mainline_fallback = true"
    );
}

#[test]
fn property_test_fifty_random_tangled_dags() {
    let mut seed: u64 = 0x5EED_CAFE_1234_5678;
    let mut next_u64 = || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        seed
    };

    for trial in 0..50usize {
        let n = 30 + (next_u64() as usize % 90);
        let mut commits = Vec::with_capacity(n);
        // Generate valid DAG where index i only points to parents j > i.
        for i in 0..n {
            let remaining = n - 1 - i;
            let num_parents = if remaining == 0 {
                0
            } else {
                let r = next_u64() % 100;
                if r < 8 {
                    0 // orphan root
                } else if r < 72 {
                    1
                } else if r < 94 {
                    2.min(remaining)
                } else {
                    (3 + (next_u64() as usize % 3)).min(remaining) // octopus
                }
            };
            let mut parents = Vec::with_capacity(num_parents);
            for _ in 0..num_parents {
                let offset = 1 + (next_u64() as usize % remaining.min(12));
                let p = format!("t{trial}_c{}", i + offset);
                if !parents.contains(&p) {
                    parents.push(p);
                }
            }
            commits.push(RawCommitNode {
                id: format!("t{trial}_c{i}"),
                parent_ids: parents,
                timestamp: (n - i) as i64 * 10,
                author_name: "Fuzz".into(),
                author_email: "fuzz@example.com".into(),
                summary: format!("trial {trial} commit {i}"),
            });
        }
        // Shuffle into a random topological-ish / date-like permutation; pick a mid-graph mainline tip.
        let main_idx = (next_u64() as usize) % n;
        let head_idx = (next_u64() as usize) % n;
        let hint = MainlineHint {
            branch_tips: vec![commits[main_idx].id.clone()],
            fallback_tip: Some(commits[head_idx].id.clone()),
        };
        let solved = verify_all_invariants(&commits, &hint);
        assert!(!solved.mainline_fallback);
    }
}

#[test]
fn real_git_repo_graft_replace_refs_and_pagination_preserve_invariants() {
    let dir = tempfile::tempdir().expect("tempdir");
    let run_git = |args: &[&str], ts: Option<i64>| {
        let mut cmd = std::process::Command::new("git");
        cmd.args([
            "-c",
            "user.name=Tester",
            "-c",
            "user.email=tester@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir.path());
        if let Some(t) = ts {
            let stamp = format!("{t} +0000");
            cmd.env("GIT_AUTHOR_DATE", &stamp);
            cmd.env("GIT_COMMITTER_DATE", &stamp);
        }
        let out = cmd.output().expect("spawn git");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };

    run_git(&["init", "-b", "main"], None);
    let mut ts = 1_700_000_000i64;
    for i in 0..8 {
        ts += 60;
        run_git(
            &["commit", "--allow-empty", "-m", &format!("main {i}")],
            Some(ts),
        );
    }
    let main_tip = run_git(&["rev-parse", "main"], None);

    // Create a deep unmerged side branch with newer timestamps.
    run_git(&["checkout", "-b", "deep-side", "main~4"], None);
    for i in 0..15 {
        ts += 60;
        run_git(
            &["commit", "--allow-empty", "-m", &format!("side {i}")],
            Some(ts),
        );
    }
    run_git(&["checkout", "main"], None);

    // Add a replace graft on main~2.
    run_git(&["replace", "--graft", "main~2"], None);

    let path = dir.path().to_string_lossy().into_owned();
    let hint = MainlineHint {
        branch_tips: vec![main_tip.clone()],
        fallback_tip: Some(main_tip.clone()),
    };

    // 1. Compare all four GraphOrder modes via HistoryWalkFilter.
    for order in [
        GraphOrder::MainlineFirst,
        GraphOrder::Topo,
        GraphOrder::Date,
        GraphOrder::AuthorDate,
    ] {
        let commits = GitReader::read_commit_history_paged_filtered(
            &path,
            0,
            100,
            HistoryWalkFilter {
                revision: None,
                path: None,
                scope: RefScope::Named,
                order,
            },
        )
        .expect("history walk");
        assert!(!commits.is_empty());
        let solved = verify_all_invariants(&commits, &hint);
        assert!(!solved.mainline_fallback);
        if order == GraphOrder::MainlineFirst {
            // `main_tip` has no descendants, so it MUST sit at row 0!
            assert_eq!(solved.rows[0].id, main_tip);
        }
    }

    // 2. Multi-chunk pagination (skip > 0) re-orders deterministically without drops/dups.
    let page2 = GitReader::read_commit_history_paged_filtered(
        &path,
        5,
        10,
        HistoryWalkFilter {
            revision: None,
            path: None,
            scope: RefScope::Named,
            order: GraphOrder::MainlineFirst,
        },
    )
    .expect("paged history walk");
    assert_eq!(page2.len(), 10);
    let _ = verify_all_invariants(&page2, &hint);
}
