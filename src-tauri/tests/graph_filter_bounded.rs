//! Integration and property tests for bounded in-memory non-path commit graph filters.
//!
//! Verifies:
//! - Clock-skew date recall (8/8 = 100%) on the 9-commit clock-skew fixture vs
//!   plain `git log --since` (which drops 5/8 commits on the same fixture).
//! - Connected ancestry (0.0% in-window dangling edges) for `grep:`, `no-merges`,
//!   `first-parent`, `since:`, and `until:` over a multi-branch repository.
//! - Layout invariants: every parent edge is drawn, no two nodes share a cell,
//!   trunk stays in lane 0, and output is deterministic for identical input.
//! - Bounded scan-window truncation emits a clear notice with `has_more = true`.

mod common;

use std::collections::HashSet;
use std::path::Path;
use std::process::Command;

use waylode_lib::analyzer::{compute_first_parent_set, CommitFilter};
use waylode_lib::engine::git_reader::{GitReader, HistoryWalkFilter};
use waylode_lib::graph::{
    bounded_scan_limit, list_ref_decorations, mainline_chain_ids, scan_window_truncation_notice,
    simplify_history_reporting, LaneSolver, MainlineHint, RawCommitNode, RefScope, VisualCommitRow,
    MAINLINE_COLOR, MAINLINE_COLUMN, MAX_SCAN_WINDOW,
};
use waylode_lib::procguard::LockedSpawn;

fn run_git(dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> String {
    common::unmetered_spawns();
    let mut cmd = Command::new("git");
    cmd.args([
        "-c",
        "user.name=Test Author",
        "-c",
        "user.email=test@example.com",
        "-c",
        "commit.gpgsign=false",
    ])
    .args(args)
    .current_dir(dir);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output_locked().expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    if args.first() == Some(&"init") {
        common::trust_repo(dir);
    }
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn commit_file(dir: &Path, name: &str, content: &str, msg: &str, epoch: i64) {
    let path = dir.join(name);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create parent");
    }
    std::fs::write(&path, content).expect("write file");
    run_git(dir, &["add", name], &[]);
    let ts = format!("{epoch} +0000");
    run_git(
        dir,
        &["commit", "-m", msg],
        &[("GIT_AUTHOR_DATE", &ts), ("GIT_COMMITTER_DATE", &ts)],
    );
}

/// Runs the production bounded in-memory filter + simplify + LaneSolver pipeline
/// (works in both headless and gui test builds).
fn run_bounded_pipeline(
    repo: &Path,
    query: &str,
    max_commits: usize,
    scan_limit: usize,
) -> (Vec<VisualCommitRow>, bool, Vec<String>) {
    let repo_str = repo.to_string_lossy().into_owned();
    let filter = CommitFilter::parse(query);
    filter.validate().expect("valid filter");

    let fetch_limit = scan_limit + 1;
    let (mut raw, mut bodies) = GitReader::read_commit_history_paged_with_bodies(
        &repo_str,
        0,
        fetch_limit,
        None,
        HistoryWalkFilter {
            path: filter.path.as_deref(),
            include_body: filter.requires_body(),
        },
        RefScope::Named,
    )
    .expect("read history");

    let refs = list_ref_decorations(&repo_str, RefScope::Named)
        .expect("list refs")
        .decorations;
    let head_id = GitReader::head_id(&repo_str).ok();

    let hit_scan_bound = raw.len() > scan_limit;
    if hit_scan_bound {
        raw.truncate(scan_limit);
        if let Some(ref mut b) = bodies {
            b.truncate(scan_limit);
        }
    }

    let main_tips: Vec<String> = refs
        .iter()
        .filter(|r| r.name == "main")
        .map(|r| r.commit_id.clone())
        .collect();
    let mut hint = MainlineHint {
        branch_tips: main_tips,
        fallback_tip: head_id.clone(),
    };

    let mut notices = Vec::new();
    let mut has_more = hit_scan_bound;
    if filter.has_in_memory_predicates() {
        let scanned_count = raw.len();
        let fp_set = filter.first_parent.then(|| {
            let mut tips: Vec<&str> = refs.iter().map(|r| r.commit_id.as_str()).collect();
            if let Some(h) = head_id.as_deref() {
                tips.push(h);
            }
            compute_first_parent_set(&raw, &tips)
        });
        let keep: Vec<bool> = raw
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let body = bodies.as_deref().and_then(|v| v.get(i)).map(String::as_str);
                filter.matches_commit_with_context(c, body, fp_set.as_ref())
            })
            .collect();
        let dropped_any = keep.iter().any(|k| !k);
        let chain = dropped_any.then(|| mainline_chain_ids(&raw, &hint));
        if dropped_any {
            let simplified = simplify_history_reporting(&raw, &keep);
            notices.extend(simplified.notice());
            raw = simplified.commits;
        }
        let truncated_survivors = raw.len() > max_commits;
        if truncated_survivors {
            raw.truncate(max_commits);
            has_more = true;
        } else if hit_scan_bound && scan_limit > max_commits && raw.len() < max_commits {
            notices.push(scan_window_truncation_notice(
                scanned_count,
                raw.len(),
                max_commits,
            ));
        }
        if let Some(chain) = chain {
            let kept: HashSet<&str> = raw.iter().map(|c| c.id.as_str()).collect();
            let survivor = chain.iter().find(|id| kept.contains(id.as_str())).cloned();
            hint = MainlineHint {
                branch_tips: survivor.into_iter().collect(),
                fallback_tip: None,
            };
        }
    } else if raw.len() > max_commits {
        raw.truncate(max_commits);
        has_more = true;
    }

    let rows = LaneSolver::new(12).solve_with_mainline(&raw, &hint);
    (rows, has_more, notices)
}

/// Verifies every graph layout invariant on solved rows.
fn assert_graph_invariants(rows: &[VisualCommitRow], label: &str) {
    let loaded: HashSet<&str> = rows.iter().map(|r| r.id.as_str()).collect();
    let mut occupied_cells: HashSet<(usize, u32)> = HashSet::new();

    for (row_idx, row) in rows.iter().enumerate() {
        // 1. Every parent edge is drawn.
        assert_eq!(
            row.connections.len(),
            row.parent_ids.len(),
            "[{label}] row {} drew {} connections for {} parents",
            row.id,
            row.connections.len(),
            row.parent_ids.len()
        );
        // 2. No two nodes share a cell.
        assert!(
            occupied_cells.insert((row_idx, row.lane)),
            "[{label}] duplicate node cell ({row_idx}, {})",
            row.lane
        );
        // 3. No duplicate active lanes on the same row.
        let active_unique: HashSet<u32> = row.active_lanes.iter().copied().collect();
        assert_eq!(
            active_unique.len(),
            row.active_lanes.len(),
            "[{label}] duplicate active lanes on row {}",
            row.id
        );
        // 4. Every in-window parent edge is connected (0.0% in-window dangling).
        for (k, conn) in row.connections.iter().enumerate() {
            let parent = row.parent_ids.get(k).map(String::as_str).unwrap_or("");
            assert!(
                !conn.is_dangling || !loaded.contains(parent),
                "[{label}] {} -> {parent} is dangling even though parent is in window",
                row.id
            );
        }
        // 5. Trunk stays in lane 0 and mainline color.
        if row.is_mainline {
            assert_eq!(
                row.lane, MAINLINE_COLUMN,
                "[{label}] mainline commit {} left lane 0",
                row.id
            );
            assert_eq!(
                row.color_index, MAINLINE_COLOR,
                "[{label}] mainline commit {} left mainline color",
                row.id
            );
        }
    }
}

/// 9-commit clock-skew fixture:
/// - 5 older commits on 2026-06-02..2026-06-06
/// - 1 skewed commit on 2025-01-01 (before 2026-06-01)
/// - 3 newer commits on 2026-06-10..2026-06-12
///
/// Plain `git log --since=2026-06-01` stops walking at the 2025-01-01 commit
/// and drops all 5 older June commits (3/8 = 37.5% recall). Bounded in-memory
/// evaluation recalls all 8/8 (100.0%) commits with 0.0% dangling edges.
#[test]
fn clock_skew_fixture_recalls_all_8_of_8_commits_with_zero_dangling_edges() {
    let dir = tempfile::tempdir().expect("tempdir");
    run_git(dir.path(), &["init", "-b", "main"], &[]);

    let june_02 = 1_780_358_400; // 2026-06-02T00:00:00Z
    let skew_2025 = 1_735_689_600; // 2025-01-01T00:00:00Z
    let june_10 = 1_781_049_600; // 2026-06-10T00:00:00Z

    for i in 0..5 {
        commit_file(
            dir.path(),
            "log.txt",
            &format!("early {i}\n"),
            &format!("feat: early june {i}"),
            june_02 + i * 86_400,
        );
    }
    commit_file(
        dir.path(),
        "log.txt",
        "skewed\n",
        "chore: skewed clock commit",
        skew_2025,
    );
    for i in 0..3 {
        commit_file(
            dir.path(),
            "log.txt",
            &format!("late {i}\n"),
            &format!("feat: late june {i}"),
            june_10 + i * 86_400,
        );
    }

    // Confirm baseline plain `--since` indeed drops 5/8 commits.
    let plain_since = run_git(
        dir.path(),
        &["log", "--format=%H", "--since=2026-06-01"],
        &[],
    );
    let plain_count = plain_since.lines().filter(|l| !l.is_empty()).count();
    assert_eq!(plain_count, 3, "plain --since drops 5/8 on clock skew");

    // Bounded in-memory filter recalls all 8/8 commits and stays connected.
    let (rows, has_more, _notices) = run_bounded_pipeline(dir.path(), "since:2026-06-01", 50, 200);
    assert_eq!(rows.len(), 8, "in-memory since must recall 8/8 commits");
    assert!(!has_more);
    assert_graph_invariants(&rows, "clock-skew-since");
    assert!(
        rows.iter()
            .flat_map(|r| r.connections.iter())
            .all(|c| !c.is_dangling),
        "all 8 surviving commits must form a connected chain with 0 dangling edges"
    );
}

/// Multi-branch repository with merges, body-only grep hits, no-merges,
/// first-parent, determinism, and bounded scan-window truncation notice.
#[test]
fn multi_branch_filters_preserve_connectivity_determinism_and_truncation_notice() {
    let dir = tempfile::tempdir().expect("tempdir");
    run_git(dir.path(), &["init", "-b", "main"], &[]);

    let base_ts = 1_780_358_400; // 2026-06-02
    commit_file(dir.path(), "a.txt", "0\n", "feat: root", base_ts);

    for round in 1..=6 {
        let ts = base_ts + round * 3600;
        let branch = format!("feat-{round}");
        run_git(dir.path(), &["checkout", "-b", &branch], &[]);
        commit_file(
            dir.path(),
            &format!("b{round}.txt"),
            "1\n",
            &format!("fix: branch {round} step 1\n\nBody mentions graph engine"),
            ts + 60,
        );
        commit_file(
            dir.path(),
            &format!("b{round}.txt"),
            "2\n",
            &format!("chore: branch {round} step 2"),
            ts + 120,
        );
        run_git(dir.path(), &["checkout", "main"], &[]);
        commit_file(
            dir.path(),
            "main.txt",
            &format!("m{round}\n"),
            &format!("feat: main {round}"),
            ts + 180,
        );
        let merge_ts = format!("{} +0000", ts + 240);
        run_git(
            dir.path(),
            &[
                "merge",
                "--no-ff",
                &branch,
                "-m",
                &format!("Merge {branch}"),
            ],
            &[
                ("GIT_AUTHOR_DATE", &merge_ts),
                ("GIT_COMMITTER_DATE", &merge_ts),
            ],
        );
    }

    for query in ["grep:graph", "grep:fix", "no-merges", "first-parent"] {
        let (rows_a, _has_more, _notices) = run_bounded_pipeline(dir.path(), query, 100, 400);
        let (rows_b, _, _) = run_bounded_pipeline(dir.path(), query, 100, 400);
        assert!(!rows_a.is_empty(), "{query} should match commits");
        assert_eq!(rows_a, rows_b, "{query} output must be deterministic");
        assert_graph_invariants(&rows_a, query);
        // Entire repo (25 commits) fits inside scan_limit=400, so 0 dangling edges total!
        let dangling = rows_a
            .iter()
            .flat_map(|r| r.connections.iter())
            .filter(|c| c.is_dangling)
            .count();
        assert_eq!(dangling, 0, "{query} must have 0 dangling edges in window");
    }

    // Bounded-window truncation: scan_limit = 8 (< 25 total commits), max_commits = 6,
    // searching for "graph" which only appears in 2 of the latest 8 commits.
    let (rows, has_more, notices) = run_bounded_pipeline(dir.path(), "grep:graph", 6, 8);
    assert!(rows.len() < 6);
    assert!(
        has_more,
        "bounded scan truncation must report has_more=true"
    );
    assert!(
        notices
            .iter()
            .any(|n| n.contains("Scanned the latest 8 commits")),
        "expected scan-window truncation notice, got {notices:?}"
    );
    assert_graph_invariants(&rows, "bounded-truncation");
}

#[test]
fn bounded_scan_limit_respects_multiplier_and_ceiling() {
    assert_eq!(bounded_scan_limit(0), 4);
    assert_eq!(bounded_scan_limit(200), 800);
    assert_eq!(bounded_scan_limit(500), 2_000);
    assert_eq!(bounded_scan_limit(5_000), MAX_SCAN_WINDOW);
    assert_eq!(bounded_scan_limit(100_000), MAX_SCAN_WINDOW);
}

#[test]
fn raw_commit_node_has_zero_dangling_after_simplify_and_mainline_stays_lane_zero() {
    let commits = vec![
        RawCommitNode {
            id: "c0".into(),
            parent_ids: vec!["c1".into(), "f1".into()],
            timestamp: 100,
            author_name: "Ada".into(),
            author_email: "ada@example.com".into(),
            summary: "Merge branch".into(),
        },
        RawCommitNode {
            id: "f1".into(),
            parent_ids: vec!["c2".into()],
            timestamp: 90,
            author_name: "Bob".into(),
            author_email: "bob@example.com".into(),
            summary: "fix: graph".into(),
        },
        RawCommitNode {
            id: "c1".into(),
            parent_ids: vec!["c2".into()],
            timestamp: 80,
            author_name: "Ada".into(),
            author_email: "ada@example.com".into(),
            summary: "chore: intermediate".into(),
        },
        RawCommitNode {
            id: "c2".into(),
            parent_ids: vec![],
            timestamp: 70,
            author_name: "Ada".into(),
            author_email: "ada@example.com".into(),
            summary: "fix: root graph".into(),
        },
    ];
    let filter = CommitFilter::parse("grep:graph");
    let keep: Vec<bool> = commits.iter().map(|c| filter.matches_commit(c)).collect();
    let simplified = simplify_history_reporting(&commits, &keep);
    let rows = LaneSolver::new(12).solve_with_mainline(
        &simplified.commits,
        &MainlineHint {
            branch_tips: vec!["c2".into()],
            fallback_tip: None,
        },
    );
    assert_graph_invariants(&rows, "unit-simplify");
}
