//! Cross-reload lane continuity contract: unaffected in-window branch segments
//! must keep their prior `(column, color)` (zero lane moves) across incremental
//! commits and ref moves, while history rewrites and force-pushes fall back
//! cleanly to a full walk and still apply `LaneHint` continuity to surviving
//! segments.

mod common;

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;
use waylode_lib::commands::{
    cmd_get_commit_graph, decode_commit_graph_payload, graph_window_cache_stats, CommitGraphPayload,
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

fn hints_from(rows: &[VisualCommitRow]) -> HashMap<String, LaneHint> {
    rows.iter()
        .map(|r| {
            (
                r.id.clone(),
                LaneHint {
                    column: r.lane,
                    color: r.color_index,
                },
            )
        })
        .collect()
}

fn count_moved_nodes(before: &[VisualCommitRow], after: &[VisualCommitRow]) -> usize {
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
        .count()
}

#[test]
fn zero_lane_moves_for_unaffected_segments_on_incremental_commit_and_new_branch() {
    // Initial graph: main (col 0), feature_a (col 1), feature_b (col 2).
    let base_commits = vec![
        make_commit("m2", vec!["m1"]),
        make_commit("fa2", vec!["fa1"]),
        make_commit("fa1", vec!["m0"]),
        make_commit("fb2", vec!["fb1"]),
        make_commit("fb1", vec!["m0"]),
        make_commit("m1", vec!["m0"]),
        make_commit("m0", vec![]),
    ];
    let mainline = MainlineHint {
        branch_tips: vec!["m2".to_string()],
        fallback_tip: None,
    };
    let initial = LaneSolver::new(12).solve_with_mainline(base_commits.clone(), &mainline);
    let hints = hints_from(&initial);

    // 1. New commit appended on main: every surviving commit stays put.
    let mut after_main_commit = vec![make_commit("m3", vec!["m2"])];
    after_main_commit.extend(base_commits.clone());
    let mainline_next = MainlineHint {
        branch_tips: vec!["m3".to_string()],
        fallback_tip: None,
    };
    let solved_main =
        LaneSolver::new(12).solve_with_hints(after_main_commit, &mainline_next, &hints);
    assert_eq!(
        count_moved_nodes(&initial, &solved_main),
        0,
        "appending a commit on main must move 0 unaffected nodes"
    );

    // 2. Brand new branch `fc` introduced ABOVE `fa` and `fb`:
    // Without hints, `fc` takes col 1 and cascade-displaces both `fa` and `fb`.
    // With `solve_with_hints`, `fa` and `fb` keep their exact columns and colors.
    let with_new_branch = vec![
        make_commit("fc1", vec!["m0"]),
        make_commit("m2", vec!["m1"]),
        make_commit("fa2", vec!["fa1"]),
        make_commit("fa1", vec!["m0"]),
        make_commit("fb2", vec!["fb1"]),
        make_commit("fb1", vec!["m0"]),
        make_commit("m1", vec!["m0"]),
        make_commit("m0", vec![]),
    ];
    let stateless = LaneSolver::new(12).solve_with_mainline(with_new_branch.clone(), &mainline);
    assert!(
        count_moved_nodes(&initial, &stateless) > 0,
        "stateless baseline should displace existing branches when a new branch appears above them"
    );
    let hinted = LaneSolver::new(12).solve_with_hints(with_new_branch, &mainline, &hints);
    assert_eq!(
        count_moved_nodes(&initial, &hinted),
        0,
        "solve_with_hints must keep 0 lane moves for unaffected segments when a new branch appears"
    );

    // 3. New commit appended on `feature_a`: `fa3` inherits `fa2`'s column and
    // color, and 0 surviving nodes move.
    let mut after_fa_commit = vec![make_commit("fa3", vec!["fa2"])];
    after_fa_commit.extend(base_commits);
    let solved_fa = LaneSolver::new(12).solve_with_hints(after_fa_commit, &mainline, &hints);
    assert_eq!(
        count_moved_nodes(&initial, &solved_fa),
        0,
        "committing on feature_a must move 0 surviving nodes"
    );
    let fa2 = solved_fa.iter().find(|r| r.id == "fa2").unwrap();
    let fa3 = solved_fa.iter().find(|r| r.id == "fa3").unwrap();
    assert_eq!(
        (fa3.lane, fa3.color_index),
        (fa2.lane, fa2.color_index),
        "new commit on feature_a should inherit its branch's lane and color"
    );
}

#[test]
fn deferred_close_refinement_respects_lane_hints_with_zero_moves() {
    // Same topology where `s` (`s0 -> s1 -> shared_a`) has an unallocated
    // `close_into` target `t` (`t0 -> shared_a`) at birth. Without hints,
    // refinement relocates `s` from col 1 to col 4 to avoid crossing `blocker`
    // (col 2). When `s0` is hinted at col 1, refinement must leave `s` pinned at
    // col 1 (0 lane moves for hinted segments).
    let commits = vec![
        make_commit("m0", vec!["m1"]),
        make_commit("sl0", vec!["sl1"]),
        make_commit("blocker0", vec!["blocker1"]),
        make_commit("sr0", vec!["sr1"]),
        make_commit("sr2", vec![]),
        make_commit("sl1", vec![]),
        make_commit("sr1", vec![]),
        make_commit("s0", vec!["s1"]),
        make_commit("t0", vec!["shared_a"]),
        make_commit("s1", vec!["shared_a"]),
        make_commit("shared_a", vec!["m1"]),
        make_commit("blocker1", vec!["m1"]),
        make_commit("m1", vec![]),
    ];

    let unhinted = LaneSolver::new(12).solve(commits.clone());
    let s0_unhinted = unhinted.iter().find(|r| r.id == "s0").unwrap();
    assert_eq!(
        s0_unhinted.lane, 4,
        "unhinted solve should refine s0 into col 4"
    );

    // Pin `s0` at col 1 via LaneHint: refinement must NOT move a hinted segment.
    let mut pinned_hints = HashMap::new();
    pinned_hints.insert(
        "s0".to_string(),
        LaneHint {
            column: 1,
            color: 3,
        },
    );
    let hinted = LaneSolver::new(12).solve_with_hints(
        commits.clone(),
        &MainlineHint::default(),
        &pinned_hints,
    );
    let s0_hinted = hinted.iter().find(|r| r.id == "s0").unwrap();
    let s1_hinted = hinted.iter().find(|r| r.id == "s1").unwrap();
    assert_eq!(
        (s0_hinted.lane, s0_hinted.color_index),
        (1, 3),
        "refinement must keep hinted segment s0 pinned at its prior (column, color)"
    );
    assert_eq!(s1_hinted.lane, 1);

    // Self-hinting the unhinted layout after prepending a new commit on main
    // must keep 0 moves across every surviving commit.
    let prior_hints = hints_from(&unhinted);
    let mut with_new_main = vec![make_commit("m_new", vec!["m0"])];
    with_new_main.extend(commits);
    let mainline_next = MainlineHint {
        branch_tips: vec!["m_new".to_string()],
        fallback_tip: None,
    };
    let next = LaneSolver::new(12).solve_with_hints(with_new_main, &mainline_next, &prior_hints);
    assert_eq!(
        count_moved_nodes(&unhinted, &next),
        0,
        "prepending a commit on main with prior hints must move 0 surviving nodes"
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

#[test]
fn end_to_end_incremental_reload_preserves_lanes_and_handles_rewrites() {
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
    git_with_date(
        &repo,
        &["commit", "--allow-empty", "-q", "-m", "root"],
        "2024-01-01T00:00:01Z",
    );
    // Two side branches off root.
    git_with_date(
        &repo,
        &["checkout", "-q", "-b", "feat-a"],
        "2024-01-01T00:00:02Z",
    );
    git_with_date(
        &repo,
        &["commit", "--allow-empty", "-q", "-m", "feat-a 1"],
        "2024-01-01T00:00:03Z",
    );
    git_with_date(
        &repo,
        &["checkout", "-q", "-b", "feat-b", "main"],
        "2024-01-01T00:00:04Z",
    );
    git_with_date(
        &repo,
        &["commit", "--allow-empty", "-q", "-m", "feat-b 1"],
        "2024-01-01T00:00:05Z",
    );
    git_with_date(&repo, &["checkout", "-q", "main"], "2024-01-01T00:00:06Z");
    git_with_date(
        &repo,
        &["commit", "--allow-empty", "-q", "-m", "main 1"],
        "2024-01-01T00:00:07Z",
    );
    common::unmetered_spawns();
    common::trust_repo(&repo);
    std::thread::sleep(Duration::from_secs(4));

    let first = load_graph(&path, 50, None);
    let token1 = first.graph_token.clone().expect("settled token 1");

    // 1. Single commit appended to main -> spliced reload with 0 lane moves.
    git_with_date(
        &repo,
        &["commit", "--allow-empty", "-q", "-m", "main 2"],
        "2024-01-02T00:00:00Z",
    );
    std::thread::sleep(Duration::from_secs(4));
    let second = load_graph(&path, 50, Some(token1));
    assert!(!second.unchanged && !second.window_unchanged);
    assert_eq!(second.rows.len(), first.rows.len() + 1);
    assert_eq!(
        count_moved_nodes(&first.rows, &second.rows),
        0,
        "single-commit reload must move 0 unaffected nodes"
    );
    let token2 = second.graph_token.clone().expect("settled token 2");

    // 2. New branch created above existing branches -> 0 lane moves for feat-a & feat-b.
    git_with_date(
        &repo,
        &["checkout", "-q", "-b", "feat-c", "main"],
        "2024-01-03T00:00:00Z",
    );
    git_with_date(
        &repo,
        &["commit", "--allow-empty", "-q", "-m", "feat-c 1"],
        "2024-01-03T00:01:00Z",
    );
    std::thread::sleep(Duration::from_secs(4));
    let third = load_graph(&path, 50, Some(token2));
    assert_eq!(
        count_moved_nodes(&second.rows, &third.rows),
        0,
        "new side branch must move 0 unaffected nodes"
    );
    let token3 = third.graph_token.clone().expect("settled token 3");

    // 3. History rewrite (`commit --amend`) on feat-c -> falls back cleanly to
    // full walk, matches cold walk, and keeps feat-a / feat-b / main lanes intact.
    git_with_date(
        &repo,
        &[
            "commit",
            "--amend",
            "--allow-empty",
            "-q",
            "-m",
            "feat-c 1 amended",
        ],
        "2024-01-04T00:00:00Z",
    );
    std::thread::sleep(Duration::from_secs(4));
    let fourth = load_graph(&path, 50, Some(token3));
    let cold_fourth = load_graph(&path, 50, None);
    let ids_fourth: Vec<&str> = fourth.rows.iter().map(|r| r.id.as_str()).collect();
    let ids_cold: Vec<&str> = cold_fourth.rows.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(
        ids_fourth, ids_cold,
        "rewrite fallback must match cold walk"
    );
    assert_eq!(
        count_moved_nodes(&third.rows, &fourth.rows),
        0,
        "surviving segments must keep their lanes across a rewrite fallback"
    );

    // Cache stats stay strictly within configured caps.
    let (entries, total_bytes, total_rows) = graph_window_cache_stats();
    assert!(entries <= 64, "entries cap exceeded: {entries}");
    assert!(
        total_bytes <= 64 * 1024 * 1024,
        "bytes cap exceeded: {total_bytes}"
    );
    assert!(total_rows <= 150_000, "rows cap exceeded: {total_rows}");
}

struct SplitMix64(u64);

impl SplitMix64 {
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

fn assert_no_cell_collisions(rows: &[VisualCommitRow], seed: u64) {
    let max_lane = rows
        .iter()
        .flat_map(|r| std::iter::once(r.lane).chain(r.active_lanes.iter().copied()))
        .max()
        .unwrap_or(0) as usize;
    let mut lane_commit_rows: Vec<Vec<usize>> = vec![Vec::new(); max_lane + 1];

    for (i, row) in rows.iter().enumerate() {
        assert_eq!(row.active_lanes.len(), row.active_lane_colors.len());
        assert!(row.active_lanes.windows(2).all(|w| w[0] < w[1]));
        let pos = row
            .active_lanes
            .binary_search(&row.lane)
            .unwrap_or_else(|_| panic!("seed {seed:#x} row {i}: own lane missing"));
        assert_eq!(row.active_lane_colors[pos], row.color_index);
        lane_commit_rows[row.lane as usize].push(i);
    }

    for (i, row) in rows.iter().enumerate() {
        for (k, conn) in row.connections.iter().enumerate() {
            if conn.is_dangling {
                continue;
            }
            let target = i + conn.to_row_offset as usize;
            assert!(target < rows.len());
            assert_eq!(
                conn.to_lane, rows[target].lane,
                "seed {seed:#x} row {i} conn {k}: parent-lane landing mismatch"
            );
            if k == 0 && conn.from_lane != conn.to_lane {
                let col_rows = &lane_commit_rows[conn.from_lane as usize];
                let idx = col_rows.partition_point(|&r| r <= i);
                if let Some(&mid_row) = col_rows.get(idx) {
                    assert!(
                        mid_row >= target,
                        "seed {seed:#x} cell collision at ({mid_row}, {})",
                        conn.from_lane
                    );
                }
            }
        }
    }
}

/// Generates a wide multi-worktree graph (newest-first) with `worktrees`
/// concurrent branches, merges, and shared release bases, returning the commits
/// along with `(main_tip_id, shared_base_id, worktree_tip_ids)`.
fn generate_wide_worktree_graph(
    total_commits: usize,
    worktrees: usize,
    seed: u64,
) -> (Vec<RawCommitNode>, String, String, Vec<String>) {
    let mut rng = SplitMix64::new(seed);
    let mut oldest_first: Vec<RawCommitNode> = Vec::with_capacity(total_commits);
    let id_of = |idx: usize| format!("wt{seed:04x}_{idx:06}");

    oldest_first.push(make_commit(&id_of(0), vec![]));
    let mut main_head = 0usize;
    let mut shared_base = 0usize;
    let mut branch_heads: Vec<usize> = vec![0; worktrees];

    for head in branch_heads.iter_mut() {
        let idx = oldest_first.len();
        oldest_first.push(make_commit(&id_of(idx), vec![&id_of(0)]));
        *head = idx;
    }

    let body_limit = total_commits - (worktrees + 2);
    while oldest_first.len() < body_limit {
        let idx = oldest_first.len();
        let roll = rng.range(100);
        if roll < 14 {
            let parents = if roll < 7 {
                let b = rng.range(worktrees);
                let bh = branch_heads[b];
                if bh != main_head {
                    branch_heads[b] = shared_base;
                    vec![id_of(main_head), id_of(bh)]
                } else {
                    vec![id_of(main_head)]
                }
            } else {
                vec![id_of(main_head)]
            };
            oldest_first.push(make_commit(
                &id_of(idx),
                parents.iter().map(String::as_str).collect(),
            ));
            main_head = idx;
            if idx % 1024 < 16 {
                shared_base = main_head;
            }
        } else if roll < 24 {
            let b1 = rng.range(worktrees);
            let b2 = (b1 + 1 + rng.range(worktrees - 1)) % worktrees;
            let p1 = branch_heads[b1];
            let p2 = branch_heads[b2];
            let parents = if p1 != p2 {
                vec![id_of(p1), id_of(p2)]
            } else {
                vec![id_of(p1)]
            };
            oldest_first.push(make_commit(
                &id_of(idx),
                parents.iter().map(String::as_str).collect(),
            ));
            branch_heads[b1] = idx;
        } else {
            let b = rng.range(worktrees);
            let p = branch_heads[b];
            oldest_first.push(make_commit(&id_of(idx), vec![&id_of(p)]));
            branch_heads[b] = idx;
        }
    }

    for head in branch_heads.iter_mut() {
        let idx = oldest_first.len();
        let p = *head;
        oldest_first.push(make_commit(&id_of(idx), vec![&id_of(p)]));
        *head = idx;
    }
    while oldest_first.len() < total_commits {
        let idx = oldest_first.len();
        oldest_first.push(make_commit(&id_of(idx), vec![&id_of(main_head)]));
        main_head = idx;
    }

    let main_tip_id = id_of(main_head);
    let shared_base_id = id_of(shared_base);
    let worktree_tip_ids: Vec<String> = branch_heads.into_iter().map(id_of).collect();
    oldest_first.reverse();
    (oldest_first, main_tip_id, shared_base_id, worktree_tip_ids)
}

#[test]
fn zero_lane_moves_on_wide_generated_multi_worktree_graphs() {
    let cases: [(usize, usize, u64); 2] = [(100_000, 60, 0x7001), (20_000, 72, 0x7002)];

    for (total_commits, worktrees, seed) in cases {
        let (base_commits, main_tip, shared_base, worktree_tips) =
            generate_wide_worktree_graph(total_commits, worktrees, seed);
        let mainline = MainlineHint {
            branch_tips: vec![main_tip.clone()],
            fallback_tip: None,
        };
        let initial = LaneSolver::new(12).solve_with_mainline(base_commits.clone(), &mainline);
        assert_no_cell_collisions(&initial, seed);
        let peak_width = initial.iter().map(|r| r.lane).max().unwrap_or(0) + 1;
        assert!(
            peak_width >= 50,
            "seed {seed:#x}: expected >=50 concurrent lanes, got {peak_width}"
        );
        let hints = hints_from(&initial);

        // 1. Append a new commit on mainline: 0 surviving nodes may move.
        let new_main_id = format!("wt{seed:04x}_main_next");
        let mut after_main = Vec::with_capacity(base_commits.len() + 1);
        after_main.push(make_commit(&new_main_id, vec![&main_tip]));
        after_main.extend(base_commits.iter().cloned());
        let mainline_next = MainlineHint {
            branch_tips: vec![new_main_id.clone()],
            fallback_tip: None,
        };
        let solved_main = LaneSolver::new(12).solve_with_hints(after_main, &mainline_next, &hints);
        assert_no_cell_collisions(&solved_main, seed);
        assert_eq!(
            count_moved_nodes(&initial, &solved_main),
            0,
            "seed {seed:#x}: appending a commit on mainline moved unaffected nodes"
        );

        // 2. Introduce a brand-new worktree branch above all 60+ existing
        // worktrees anchored to the shared release base: 0 unaffected nodes may move.
        let new_wt_id = format!("wt{seed:04x}_new_worktree_tip");
        let mut after_new_branch = Vec::with_capacity(base_commits.len() + 1);
        after_new_branch.push(make_commit(&new_wt_id, vec![&shared_base]));
        after_new_branch.extend(base_commits.iter().cloned());
        let solved_new_branch =
            LaneSolver::new(12).solve_with_hints(after_new_branch, &mainline, &hints);
        assert_no_cell_collisions(&solved_new_branch, seed);
        assert_eq!(
            count_moved_nodes(&initial, &solved_new_branch),
            0,
            "seed {seed:#x}: introducing a new worktree branch moved unaffected nodes"
        );

        // 3. Advance 5 worktree branches while leaving 55+ other worktrees
        // untouched: 0 surviving nodes may move.
        let mut after_wt_commits = Vec::with_capacity(base_commits.len() + 5);
        for (i, tip) in worktree_tips.iter().take(5).enumerate() {
            after_wt_commits.push(make_commit(
                &format!("wt{seed:04x}_adv_{i}"),
                vec![tip.as_str()],
            ));
        }
        after_wt_commits.extend(base_commits.iter().cloned());
        let solved_wt_adv =
            LaneSolver::new(12).solve_with_hints(after_wt_commits, &mainline, &hints);
        assert_no_cell_collisions(&solved_wt_adv, seed);
        assert_eq!(
            count_moved_nodes(&initial, &solved_wt_adv),
            0,
            "seed {seed:#x}: advancing 5 worktrees moved unaffected nodes"
        );

        // 4. Incremental prefix solve on a mainline commit must also preserve
        // every surviving node's `(lane, color_index)` when it converges.
        let prefix = vec![make_commit(&new_main_id, vec![&main_tip])];
        if let Some(inc) = LaneSolver::new(12).solve_incremental_prefix(
            &prefix,
            &initial,
            base_commits.len() + 1,
            &mainline_next,
            Some(&main_tip),
            None,
        ) {
            let mut combined = inc.prefix_rows;
            combined.extend(initial[inc.converged_at_old_row..].iter().cloned());
            assert_no_cell_collisions(&combined, seed);
            assert_eq!(
                count_moved_nodes(&initial, &combined),
                0,
                "seed {seed:#x}: incremental prefix solve moved unaffected nodes"
            );
        }
    }
}
