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
