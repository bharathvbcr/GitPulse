// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Parity and regression tests for the unified incremental commit-graph session
//! (`SolvedGraphSession`, `LaneSolver::solve_incremental_prefix`, and
//! `cmd_get_commit_graph`).
//!
//! Verifies:
//! 1. 100k-commit sessions stay cached in `GraphSessionCache` within
//!    `MAX_CACHED_GRAPH_BYTES` (256 MiB) instead of being silently dropped by
//!    the retired 24 MiB `GraphWindowCache`.
//! 2. Prefix-only incremental re-solves (`LaneSolver::solve_incremental_prefix`
//!    and `SolvedGraphSession::apply_incremental_prefix`) produce identical
//!    `VisualCommitRow` output and `crossing_edges_at` slices as a full
//!    `LaneSolver::solve_with_hints` pass on single-tip, non-newest-parent,
//!    and multi-tip updates (both with and without tail truncation).
//! 3. Automatic fallback (`None`) triggers when the mainline anchor changes or
//!    convergence exceeds `MAX_PREFIX_CONVERGENCE_ROWS`.
//! 4. End-to-end `cmd_get_commit_graph` incremental reloads (single-tip,
//!    non-newest-parent, and multi-tip) match fresh uncached reloads, and
//!    coarsened ref-only moves above `DEFAULT_COARSEN_THRESHOLD` (5,000+
//!    commits) return `window_unchanged: true` when pinned ref boundaries are
//!    unchanged while invalidating when a ref lands on an unlabelled commit.

#[path = "../src/test_support/env.rs"]
mod hermetic_env;

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use waylode_lib::commands::{
    cmd_get_commit_graph, commit_graph_full_walk_count_for_repo, commit_graph_slice,
    decode_commit_graph_payload, window_key_from_session, window_key_with_digest,
};
use waylode_lib::graph::{
    CoarsenMode, GraphSessionCache, LaneHint, LaneSolver, MainlineHint, RawCommitNode, SessionKey,
    SessionMetadata, SolvedGraphSession, VisualCommitRow, DEFAULT_COARSEN_THRESHOLD,
    MAX_CACHED_GRAPH_BYTES, MAX_CACHED_GRAPH_SESSIONS, MAX_PREFIX_CONVERGENCE_ROWS,
};
use waylode_lib::procguard::LockedSpawn;

fn grant_trust(repo: &Path) {
    let path = repo.to_str().expect("repo path is UTF-8");
    let preview = waylode_lib::repository_trust::inspect(path).expect("inspect repo");
    waylode_lib::repository_trust::grant(path, &preview.identity, cfg!(unix))
        .expect("approve repo");
}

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

/// Synthetic history matching `benches/graph_window.rs`: mainline with a
/// 3-commit side branch merged every 12th commit.
fn synthetic_history(count: usize) -> Vec<RawCommitNode> {
    let mut commits = Vec::with_capacity(count);
    let mut next = count;
    while next > 0 && commits.len() < count {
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

fn lane_hints_from_rows(rows: &[VisualCommitRow]) -> HashMap<String, LaneHint> {
    rows.iter()
        .map(|row| {
            (
                row.id.clone(),
                LaneHint {
                    column: row.lane,
                    color: row.color_index,
                },
            )
        })
        .collect()
}

fn assert_rows_and_crossings_match(
    incremental: &SolvedGraphSession,
    fresh: &SolvedGraphSession,
    label: &str,
) {
    assert_eq!(
        incremental.len(),
        fresh.len(),
        "{label}: row count mismatch"
    );
    assert_eq!(
        incremental.max_lane, fresh.max_lane,
        "{label}: max_lane mismatch"
    );
    assert_eq!(
        incremental.segments(),
        fresh.segments(),
        "{label}: segments mismatch"
    );
    let inc_visual = incremental.slice(0, incremental.len()).rows;
    let fresh_visual = fresh.slice(0, fresh.len()).rows;
    for (idx, (inc_row, fresh_row)) in inc_visual.iter().zip(&fresh_visual).enumerate() {
        assert_eq!(inc_row.id, fresh_row.id, "{label}: row {idx} id");
        assert_eq!(inc_row.lane, fresh_row.lane, "{label}: row {idx} lane");
        assert_eq!(
            inc_row.color_index, fresh_row.color_index,
            "{label}: row {idx} color_index"
        );
        assert_eq!(
            inc_row.active_lanes, fresh_row.active_lanes,
            "{label}: row {idx} active_lanes"
        );
        assert_eq!(
            inc_row.active_lane_colors, fresh_row.active_lane_colors,
            "{label}: row {idx} active_lane_colors"
        );
        assert_eq!(
            inc_row.connections, fresh_row.connections,
            "{label}: row {idx} connections"
        );
        assert_eq!(
            inc_row.is_mainline, fresh_row.is_mainline,
            "{label}: row {idx} is_mainline"
        );
    }

    let len = fresh.len();
    let sample_offsets = [
        0,
        1,
        2,
        5,
        12,
        25,
        len / 4,
        len / 2,
        (len * 3) / 4,
        len.saturating_sub(2),
        len.saturating_sub(1),
        len,
    ];
    for offset in sample_offsets {
        let s_inc = incremental.slice(offset, 16);
        let s_fresh = fresh.slice(offset, 16);
        assert_eq!(
            s_inc.boundary_active_lanes, s_fresh.boundary_active_lanes,
            "{label}: boundary_active_lanes mismatch at offset {offset}"
        );
        assert_eq!(
            s_inc.boundary_active_lane_colors, s_fresh.boundary_active_lane_colors,
            "{label}: boundary_active_lane_colors mismatch at offset {offset}"
        );
        assert_eq!(
            s_inc.crossing_edges, s_fresh.crossing_edges,
            "{label}: crossing_edges_at({offset}) mismatch"
        );
    }
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo)
        .env("GIT_AUTHOR_NAME", "Parity Test")
        .env("GIT_AUTHOR_EMAIL", "parity@example.com")
        .env("GIT_COMMITTER_NAME", "Parity Test")
        .env("GIT_COMMITTER_EMAIL", "parity@example.com")
        .output_locked()
        .unwrap_or_else(|err| panic!("failed to run git {args:?}: {err}"));
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn fast_import_chain(repo: &Path, count: usize, branch_name: &str) {
    use std::io::Write;
    let mut child = Command::new("git")
        .args(["fast-import", "--quiet"])
        .current_dir(repo)
        .stdin(std::process::Stdio::piped())
        .spawn_locked()
        .expect("spawn git fast-import");
    {
        let stdin = child.stdin.as_mut().expect("fast-import stdin");
        for i in 1..=count {
            let ts = 1_700_000_000i64 + i as i64;
            let msg = format!("commit {i:05}\n");
            writeln!(
                stdin,
                "commit refs/heads/{branch_name}\n\
                 mark :{i}\n\
                 committer Parity Test <parity@example.com> {ts} +0000\n\
                 data {}\n\
                 {msg}",
                msg.len()
            )
            .expect("write fast-import commit");
        }
        writeln!(stdin, "done").expect("write done");
    }
    let status = child.wait().expect("wait fast-import");
    assert!(status.success(), "git fast-import failed");
    git(repo, &["checkout", "-q", branch_name]);
}

fn decode_ipc_payload(resp: tauri::ipc::Response) -> waylode_lib::graph::CommitGraphPayload {
    let body = tauri::ipc::IpcResponse::body(resp).expect("ipc body");
    let raw_bytes = match &body {
        tauri::ipc::InvokeResponseBody::Raw(bytes) => bytes.as_slice(),
        tauri::ipc::InvokeResponseBody::Json(text) => text.as_bytes(),
    };
    decode_commit_graph_payload(raw_bytes).expect("decode commit graph payload")
}

#[test]
fn hundred_k_session_stays_cached_within_memory_budget() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let commits = synthetic_history(100_000);
    let hint = MainlineHint {
        branch_tips: vec![commits[0].id.clone()],
        fallback_tip: None,
    };
    let (rows, frontier) =
        LaneSolver::new(8).solve_with_hints_and_frontier(commits, &hint, &HashMap::new());
    assert_eq!(rows.len(), 100_000);

    let mut cache = GraphSessionCache::new(MAX_CACHED_GRAPH_SESSIONS, MAX_CACHED_GRAPH_BYTES);
    let key = SessionKey {
        repo_path: "/parity/100k".to_string(),
        view_key: 42,
        graph_token: Some("tok-100k".to_string()),
    };
    let session = cache.insert_with_metadata(
        key.clone(),
        rows,
        SessionMetadata {
            frontier: Some(frontier),
            ..SessionMetadata::default()
        },
    );

    assert!(
        session.approx_bytes <= MAX_CACHED_GRAPH_BYTES,
        "100k session ({} bytes) must fit inside MAX_CACHED_GRAPH_BYTES ({MAX_CACHED_GRAPH_BYTES})",
        session.approx_bytes
    );
    assert_eq!(
        cache.len(),
        1,
        "100k session must remain cached instead of being silently evicted"
    );
    assert!(
        cache.get_by_handle(&session.handle).is_some(),
        "cached 100k session must be retrievable by handle"
    );
    assert!(
        cache
            .touch_by_token("/parity/100k", 42, "tok-100k")
            .is_some(),
        "cached 100k session must be retrievable by (repo, view_key, token)"
    );
}

#[test]
fn prefix_only_incremental_solve_matches_full_solve_on_single_and_multi_tip_updates() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let base_count = 300;
    let base_commits = synthetic_history(base_count);
    let base_hint = MainlineHint {
        branch_tips: vec![base_commits[0].id.clone()],
        fallback_tip: None,
    };
    let (base_rows, base_frontier) = LaneSolver::new(8).solve_with_hints_and_frontier(
        base_commits.clone(),
        &base_hint,
        &HashMap::new(),
    );
    let old_mainline_id = base_commits[0].id.as_str();
    let base_session = Arc::new(SolvedGraphSession::with_metadata(
        "gh-base".to_string(),
        SessionKey {
            repo_path: "/parity/incremental".to_string(),
            view_key: 1,
            graph_token: Some("tok-0".to_string()),
        },
        base_rows.clone(),
        SessionMetadata {
            frontier: Some(base_frontier),
            ..SessionMetadata::default()
        },
    ));

    // Case 1: Single-tip advance on mainline (both full window growth and truncated window).
    for (label, max_rows) in [
        ("single-tip grow", base_count + 1),
        ("single-tip truncated", base_count),
    ] {
        let new_tip = node(base_count + 1, vec![base_commits[0].id.clone()]);
        let prefix = vec![new_tip.clone()];
        let next_hint = MainlineHint {
            branch_tips: vec![new_tip.id.clone()],
            fallback_tip: None,
        };
        let solved = LaneSolver::new(8)
            .solve_incremental_prefix_session(
                &prefix,
                &base_session,
                max_rows,
                &next_hint,
                Some(old_mainline_id),
                base_session.metadata.frontier.as_ref(),
            )
            .unwrap_or_else(|| panic!("{label}: expected prefix-only convergence"));
        assert!(
            solved.converged_at_old_row <= 32,
            "{label}: expected fast convergence, got {}",
            solved.converged_at_old_row
        );

        let updated = SolvedGraphSession::apply_incremental_prefix(
            Arc::clone(&base_session),
            "gh-updated".to_string(),
            base_session.key.clone(),
            solved,
            SessionMetadata::default(),
        )
        .unwrap_or_else(|_| panic!("{label}: apply_incremental_prefix failed"));

        let mut full_commits = Vec::with_capacity(max_rows);
        full_commits.push(new_tip);
        full_commits.extend(base_commits.iter().take(max_rows - 1).cloned());
        let hints = lane_hints_from_rows(&base_rows);
        let full_rows = LaneSolver::new(8).solve_with_hints(full_commits, &next_hint, &hints);
        let fresh =
            SolvedGraphSession::new("gh-fresh".to_string(), base_session.key.clone(), full_rows);

        assert_rows_and_crossings_match(&updated, &fresh, label);
    }

    // Case 2: Non-newest-parent commit (new side branch off an older mainline commit).
    {
        let older_parent = base_commits[7].id.clone();
        let side_tip = node(base_count + 10, vec![older_parent]);
        let prefix = vec![side_tip.clone()];
        let next_hint = MainlineHint {
            branch_tips: vec![base_commits[0].id.clone()],
            fallback_tip: None,
        };
        let solved = LaneSolver::new(8)
            .solve_incremental_prefix_session(
                &prefix,
                &base_session,
                base_count,
                &next_hint,
                Some(old_mainline_id),
                base_session.metadata.frontier.as_ref(),
            )
            .expect("non-newest-parent: expected prefix-only convergence");

        let updated = SolvedGraphSession::apply_incremental_prefix(
            Arc::clone(&base_session),
            "gh-side".to_string(),
            base_session.key.clone(),
            solved,
            SessionMetadata::default(),
        )
        .unwrap_or_else(|_| panic!("non-newest-parent: apply_incremental_prefix"));

        let mut full_commits = Vec::with_capacity(base_count);
        full_commits.push(side_tip);
        full_commits.extend(base_commits.iter().take(base_count - 1).cloned());
        let hints = lane_hints_from_rows(&base_rows);
        let full_rows = LaneSolver::new(8).solve_with_hints(full_commits, &next_hint, &hints);
        let fresh = SolvedGraphSession::new(
            "gh-fresh-side".to_string(),
            base_session.key.clone(),
            full_rows,
        );

        assert_rows_and_crossings_match(&updated, &fresh, "non-newest-parent");
    }

    // Case 3: Multi-tip update (mainline advances AND a separate side branch advances).
    {
        let main_tip = node(base_count + 20, vec![base_commits[0].id.clone()]);
        let side_tip = node(base_count + 21, vec![base_commits[10].id.clone()]);
        let prefix = vec![side_tip.clone(), main_tip.clone()];
        let next_hint = MainlineHint {
            branch_tips: vec![main_tip.id.clone()],
            fallback_tip: None,
        };
        let solved = LaneSolver::new(8)
            .solve_incremental_prefix_session(
                &prefix,
                &base_session,
                base_count,
                &next_hint,
                Some(old_mainline_id),
                base_session.metadata.frontier.as_ref(),
            )
            .expect("multi-tip: expected prefix-only convergence");

        let updated = SolvedGraphSession::apply_incremental_prefix(
            Arc::clone(&base_session),
            "gh-multi".to_string(),
            base_session.key.clone(),
            solved,
            SessionMetadata::default(),
        )
        .unwrap_or_else(|_| panic!("multi-tip: apply_incremental_prefix"));

        let mut full_commits = Vec::with_capacity(base_count);
        full_commits.push(side_tip);
        full_commits.push(main_tip);
        full_commits.extend(base_commits.iter().take(base_count - 2).cloned());
        let hints = lane_hints_from_rows(&base_rows);
        let full_rows = LaneSolver::new(8).solve_with_hints(full_commits, &next_hint, &hints);
        let fresh = SolvedGraphSession::new(
            "gh-fresh-multi".to_string(),
            base_session.key.clone(),
            full_rows,
        );

        assert_rows_and_crossings_match(&updated, &fresh, "multi-tip");
    }
}

#[test]
fn prefix_solve_falls_back_when_budget_exceeded_or_mainline_anchor_changes() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let base_count = MAX_PREFIX_CONVERGENCE_ROWS + 64;
    let base_commits = synthetic_history(base_count);
    let base_hint = MainlineHint {
        branch_tips: vec![base_commits[0].id.clone()],
        fallback_tip: None,
    };
    let (base_rows, base_frontier) = LaneSolver::new(8).solve_with_hints_and_frontier(
        base_commits.clone(),
        &base_hint,
        &HashMap::new(),
    );
    let old_mainline_id = base_commits[0].id.as_str();

    // Attachment row exceeds MAX_PREFIX_CONVERGENCE_ROWS -> must fall back (`None`).
    let deep_side = node(
        base_count + 50,
        vec![base_commits[MAX_PREFIX_CONVERGENCE_ROWS + 10].id.clone()],
    );
    let fallback_budget = LaneSolver::new(8).solve_incremental_prefix(
        &[deep_side],
        &base_rows,
        base_commits.len(),
        &base_hint,
        Some(old_mainline_id),
        Some(&base_frontier),
    );
    assert!(
        fallback_budget.is_none(),
        "attachment beyond MAX_PREFIX_CONVERGENCE_ROWS must trigger automatic full-solve fallback"
    );

    // Mainline anchor shifts onto a non-mainline commit -> must fall back (`None`).
    let non_mainline_row = base_rows
        .iter()
        .find(|row| !row.is_mainline)
        .expect("fixture has non-mainline commits");
    let shifted_main_tip = node(base_count + 51, vec![non_mainline_row.id.clone()]);
    let shifted_hint = MainlineHint {
        branch_tips: vec![shifted_main_tip.id.clone()],
        fallback_tip: None,
    };
    let fallback_mainline = LaneSolver::new(8).solve_incremental_prefix(
        &[shifted_main_tip],
        &base_rows,
        base_commits.len(),
        &shifted_hint,
        Some(old_mainline_id),
        Some(&base_frontier),
    );
    assert!(
        fallback_mainline.is_none(),
        "changing mainline anchor off the cached mainline must fall back to full solve"
    );
}

#[test]
fn cmd_get_commit_graph_multi_tip_incremental_and_coarsened_ref_only_unchanged() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let temp = tempfile::tempdir().expect("tempdir");

    // Part A: Multi-tip incremental reload parity via `cmd_get_commit_graph`.
    {
        let repo = temp.path().join("multi-tip");
        std::fs::create_dir_all(&repo).expect("mkdir");
        git(&repo, &["init", "-q", "-b", "main"]);
        fast_import_chain(&repo, 40, "main");
        // Create a side branch 5 commits behind main.
        git(&repo, &["branch", "feature", "HEAD~5"]);
        grant_trust(&repo);
        // Let filesystem mtime settle outside the racy window so tokens issue.
        std::thread::sleep(Duration::from_secs(3));

        let repo_str = repo.to_str().expect("utf8").to_string();
        let initial = decode_ipc_payload(
            tauri::async_runtime::block_on(cmd_get_commit_graph(
                repo_str.clone(),
                30,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(CoarsenMode::Off),
                None,
                None,
                None,
                Some(false),
                None,
                None,
                None,
                None,
                None,
            ))
            .expect("initial load"),
        );
        let token = initial
            .graph_token
            .clone()
            .expect("settled repo must issue a graph_token");
        assert_eq!(initial.rows.len(), 30);

        // Advance BOTH `main` and `feature` (multi-tip + non-newest-parent)
        // with distinct timestamps so git's date-order tie-breaking is unambiguous.
        let run_dated_commit = |msg: &str, ts: i64| {
            let date = format!("{ts} +0000");
            let output = Command::new("git")
                .args(["commit", "--allow-empty", "-q", "-m", msg])
                .current_dir(&repo)
                .env("GIT_AUTHOR_NAME", "Parity Test")
                .env("GIT_AUTHOR_EMAIL", "parity@example.com")
                .env("GIT_COMMITTER_NAME", "Parity Test")
                .env("GIT_COMMITTER_EMAIL", "parity@example.com")
                .env("GIT_AUTHOR_DATE", &date)
                .env("GIT_COMMITTER_DATE", &date)
                .output_locked()
                .expect("spawn dated commit");
            assert!(
                output.status.success(),
                "dated commit failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        run_dated_commit("main advance", 1_700_005_001);
        git(&repo, &["checkout", "-q", "feature"]);
        run_dated_commit("feature advance", 1_700_005_002);
        git(&repo, &["checkout", "-q", "main"]);
        std::thread::sleep(Duration::from_secs(3));

        let incremental = decode_ipc_payload(
            tauri::async_runtime::block_on(cmd_get_commit_graph(
                repo_str.clone(),
                30,
                None,
                None,
                None,
                None,
                None,
                Some(token),
                Some(CoarsenMode::Off),
                None,
                None,
                None,
                Some(false),
                None,
                None,
                None,
                None,
                None,
            ))
            .expect("incremental multi-tip load"),
        );
        assert!(!incremental.unchanged);
        assert!(!incremental.window_unchanged);
        assert_eq!(incremental.rows.len(), 30);

        let fresh = decode_ipc_payload(
            tauri::async_runtime::block_on(cmd_get_commit_graph(
                repo_str,
                30,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(CoarsenMode::Off),
                None,
                None,
                None,
                Some(false),
                None,
                None,
                None,
                None,
                None,
            ))
            .expect("fresh multi-tip load"),
        );
        assert_eq!(incremental.rows.len(), fresh.rows.len());
        for (i, (a, b)) in incremental.rows.iter().zip(&fresh.rows).enumerate() {
            assert_eq!(a.id, b.id, "multi-tip row {i} id");
            assert_eq!(a.parent_ids, b.parent_ids, "multi-tip row {i} parents");
            assert_eq!(a.lane, b.lane, "multi-tip row {i} lane");
            assert_eq!(a.color_index, b.color_index, "multi-tip row {i} color");
            assert_eq!(
                a.active_lanes, b.active_lanes,
                "multi-tip row {i} active_lanes"
            );
            assert_eq!(
                a.connections, b.connections,
                "multi-tip row {i} connections"
            );
        }
    }

    // Part B: Coarsened history above DEFAULT_COARSEN_THRESHOLD (5,000+ commits):
    // ref-only move that preserves pinned ref boundaries returns `window_unchanged: true`,
    // while adding a ref on a previously unlabelled interior commit invalidates and re-coarsens.
    {
        let repo = temp.path().join("coarsened-ref-only");
        std::fs::create_dir_all(&repo).expect("mkdir");
        git(&repo, &["init", "-q", "-b", "main"]);
        let total = DEFAULT_COARSEN_THRESHOLD + 200;
        fast_import_chain(&repo, total, "main");
        // Tag HEAD so HEAD's commit is already a pinned ref boundary.
        git(&repo, &["tag", "v1", "HEAD"]);
        grant_trust(&repo);
        std::thread::sleep(Duration::from_secs(3));

        let repo_str = repo.to_str().expect("utf8").to_string();
        let initial = decode_ipc_payload(
            tauri::async_runtime::block_on(cmd_get_commit_graph(
                repo_str.clone(),
                total,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(CoarsenMode::Auto),
                None,
                None,
                None,
                Some(false),
                None,
                None,
                None,
                None,
                None,
            ))
            .expect("initial coarsened load"),
        );
        assert!(
            initial.rows.len() < total,
            "expected coarsening above DEFAULT_COARSEN_THRESHOLD ({} rows < {total})",
            initial.rows.len()
        );
        let token_v1 = initial
            .graph_token
            .clone()
            .expect("settled coarsened repo must issue a graph_token");

        // Ref-only move: add another tag on HEAD (already a pinned boundary commit).
        git(&repo, &["tag", "v1-alias", "HEAD"]);
        std::thread::sleep(Duration::from_secs(3));

        let ref_only = decode_ipc_payload(
            tauri::async_runtime::block_on(cmd_get_commit_graph(
                repo_str.clone(),
                total,
                None,
                None,
                None,
                None,
                None,
                Some(token_v1),
                Some(CoarsenMode::Auto),
                None,
                None,
                None,
                Some(false),
                None,
                None,
                None,
                None,
                None,
            ))
            .expect("coarsened ref-only reload"),
        );
        assert!(
            ref_only.window_unchanged,
            "coarsened ref-only move preserving pinned boundaries must return window_unchanged: true"
        );
        assert!(
            ref_only.rows.is_empty(),
            "window_unchanged response must not resend solved rows"
        );
        let token_v2 = ref_only
            .graph_token
            .clone()
            .expect("ref-only reload should issue updated token");

        // Now place a new ref on an unlabelled interior commit (HEAD~2500):
        // pinned ref boundaries change, so coarsening MUST re-run.
        git(&repo, &["tag", "interior-pin", "HEAD~2500"]);
        std::thread::sleep(Duration::from_secs(3));

        let interior_pin = decode_ipc_payload(
            tauri::async_runtime::block_on(cmd_get_commit_graph(
                repo_str,
                total,
                None,
                None,
                None,
                None,
                None,
                Some(token_v2),
                Some(CoarsenMode::Auto),
                None,
                None,
                None,
                Some(false),
                None,
                None,
                None,
                None,
                None,
            ))
            .expect("coarsened interior-pin reload"),
        );
        assert!(
            !interior_pin.window_unchanged,
            "adding a ref on an unlabelled interior commit must invalidate coarsened window"
        );
        assert!(
            interior_pin.rows.len() > initial.rows.len(),
            "splitting a collapsed linear run with an interior ref must produce more rows"
        );
    }
}

#[test]
fn tail_truncation_trims_long_continuation_and_drops_orphaned_merge_segments() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    // Build a 320-commit graph containing:
    // 1. A long-span continuation/first-parent edge whose target lies near the tail
    //    (row 290 -> row 318, spanning 28 rows).
    // 2. A long-span merge edge whose secondary parent lies near the tail
    //    (row 285 merges row 286 + row 319, creating a vertical rail on a merge lane
    //    whose first commit is at row 319).
    // Prepending 4 new commits with max_rows = 320 truncates rows 316..320 (4 rows),
    // severing both the continuation edge and the merge edge across multiple rows.
    let base_count = 320usize;
    let mut base_commits = Vec::with_capacity(base_count);
    for row in 0..base_count {
        let id_num = base_count - row;
        let parents = if row == 285 {
            // Mainline merge pulling in a branch whose first commit is at row 319.
            vec![
                format!("{:040x}", base_count - 286),
                format!("{:040x}", base_count - 319),
            ]
        } else if row == 290 {
            // Side-branch commit whose first parent is far down at row 318.
            vec![format!("{:040x}", base_count - 318)]
        } else if row + 1 < base_count {
            vec![format!("{:040x}", base_count - (row + 1))]
        } else {
            Vec::new()
        };
        base_commits.push(node(id_num, parents));
    }

    let base_hint = MainlineHint {
        branch_tips: vec![base_commits[0].id.clone()],
        fallback_tip: None,
    };
    let (base_rows, base_frontier) = LaneSolver::new(8).solve_with_hints_and_frontier(
        base_commits.clone(),
        &base_hint,
        &HashMap::new(),
    );
    let old_mainline_id = base_commits[0].id.as_str();
    let base_session = Arc::new(SolvedGraphSession::with_metadata(
        "gh-trunc-base".to_string(),
        SessionKey {
            repo_path: "/parity/tail-trunc".to_string(),
            view_key: 11,
            graph_token: Some("tok-trunc-0".to_string()),
        },
        base_rows.clone(),
        SessionMetadata {
            frontier: Some(base_frontier),
            ..SessionMetadata::default()
        },
    ));

    // Prepend 4 new mainline commits, truncating 4 tail rows (including rows 318 and 319).
    let k = 4usize;
    let mut prefix = Vec::with_capacity(k);
    for i in (1..=k).rev() {
        let parent = if i == 1 {
            base_commits[0].id.clone()
        } else {
            format!("{:040x}", base_count + i - 1)
        };
        prefix.push(node(base_count + i, vec![parent]));
    }
    let next_hint = MainlineHint {
        branch_tips: vec![prefix[0].id.clone()],
        fallback_tip: None,
    };

    let solved = LaneSolver::new(8)
        .solve_incremental_prefix_session(
            &prefix,
            &base_session,
            base_count,
            &next_hint,
            Some(old_mainline_id),
            base_session.metadata.frontier.as_ref(),
        )
        .expect("4-commit prepend should converge incrementally");

    let updated = SolvedGraphSession::apply_incremental_prefix(
        Arc::clone(&base_session),
        "gh-trunc-updated".to_string(),
        base_session.key.clone(),
        solved,
        SessionMetadata::default(),
    )
    .unwrap_or_else(|_| panic!("tail-truncation apply_incremental_prefix should succeed"));

    let mut full_commits = Vec::with_capacity(base_count);
    full_commits.extend(prefix.iter().cloned());
    full_commits.extend(base_commits.iter().take(base_count - k).cloned());
    let hints = lane_hints_from_rows(&base_rows);
    let full_rows = LaneSolver::new(8).solve_with_hints(full_commits.clone(), &next_hint, &hints);
    let fresh = SolvedGraphSession::new(
        "gh-trunc-fresh".to_string(),
        base_session.key.clone(),
        full_rows,
    );

    assert_rows_and_crossings_match(&updated, &fresh, "multi-row tail truncation");
    assert_eq!(
        window_key_from_session(&updated, &[], Some("main"), Some(&prefix[0].id)),
        window_key_with_digest(&full_commits, &[], Some("main"), Some(&prefix[0].id), None),
        "window_key_from_session must match window_key_with_digest after tail truncation"
    );
}

#[test]
fn chunked_cow_structural_sharing_and_window_hash_parity_across_consecutive_updates() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let base_count = 1_500usize;
    let mut current_commits = synthetic_history(base_count);

    let initial_hint = MainlineHint {
        branch_tips: vec![current_commits[0].id.clone()],
        fallback_tip: None,
    };
    let (initial_rows, initial_frontier) = LaneSolver::new(8).solve_with_hints_and_frontier(
        current_commits.clone(),
        &initial_hint,
        &HashMap::new(),
    );
    let mut session = Arc::new(SolvedGraphSession::with_metadata(
        "gh-seq-0".to_string(),
        SessionKey {
            repo_path: "/parity/seq".to_string(),
            view_key: 99,
            graph_token: Some("tok-0".to_string()),
        },
        initial_rows,
        SessionMetadata {
            frontier: Some(initial_frontier),
            ..SessionMetadata::default()
        },
    ));
    assert!(session.block_count() >= 6);

    for (next_id, step) in (base_count + 1..).zip(1..=10usize) {
        // Hold a concurrent reader Arc across the incremental update.
        let reader_snapshot = Arc::clone(&session);
        let old_mainline_id = current_commits[0].id.clone();

        let new_tip = node(next_id, vec![old_mainline_id.clone()]);

        let next_hint = MainlineHint {
            branch_tips: vec![new_tip.id.clone()],
            fallback_tip: None,
        };
        // Alternate between fixed-size truncation and growing windows.
        let max_rows = if step % 2 == 0 {
            current_commits.len() + 1
        } else {
            current_commits.len()
        };

        let solved = LaneSolver::new(8)
            .solve_incremental_prefix_session(
                std::slice::from_ref(&new_tip),
                &session,
                max_rows,
                &next_hint,
                Some(old_mainline_id.as_str()),
                session.metadata.frontier.as_ref(),
            )
            .unwrap_or_else(|| panic!("step {step}: expected incremental convergence"));

        let probe_tail = if step % 2 == 1 {
            Some(current_commits[max_rows - 1].clone())
        } else {
            None
        };
        let updated = Arc::new(
            SolvedGraphSession::apply_incremental_prefix(
                session,
                format!("gh-seq-{step}"),
                reader_snapshot.key.clone(),
                solved,
                SessionMetadata {
                    probe_tail: probe_tail.clone(),
                    ..SessionMetadata::default()
                },
            )
            .unwrap_or_else(|_| panic!("step {step}: apply_incremental_prefix failed")),
        );

        let shared = updated.shared_block_count_with(&reader_snapshot);
        assert!(
            shared >= 3,
            "step {step}: expected untouched middle blocks to be Arc-shared (got {shared} of {})",
            updated.block_count()
        );

        // Advance reference commit list to match the updated window.
        let mut next_commits = Vec::with_capacity(max_rows);
        next_commits.push(new_tip.clone());
        next_commits.extend(current_commits.iter().take(max_rows - 1).cloned());
        current_commits = next_commits;

        let mut commits_with_probe = current_commits.clone();
        if let Some(probe) = probe_tail.as_ref() {
            commits_with_probe.push(probe.clone());
        }
        assert_eq!(
            window_key_from_session(
                &updated,
                &[],
                Some("main"),
                Some(current_commits[0].id.as_str()),
            ),
            window_key_with_digest(
                &commits_with_probe,
                &[],
                Some("main"),
                Some(current_commits[0].id.as_str()),
                None,
            ),
            "step {step}: window_key_from_session must match window_key_with_digest bit-for-bit"
        );

        session = updated;
    }

    // Verify full parity of the final session after 10 consecutive updates against a fresh solve.
    let final_hint = MainlineHint {
        branch_tips: vec![current_commits[0].id.clone()],
        fallback_tip: None,
    };
    let fresh_rows =
        LaneSolver::new(8).solve_with_hints(current_commits, &final_hint, &HashMap::new());
    let fresh =
        SolvedGraphSession::new("gh-seq-fresh".to_string(), session.key.clone(), fresh_rows);
    assert_rows_and_crossings_match(&session, &fresh, "10 consecutive updates");
}

/// Builds a deterministic wide history with `concurrent_branches` active side
/// branches alongside mainline (total `concurrent_branches + 1` concurrent
/// lanes) so a 12-color palette is saturated across the top of the graph.
fn wide_concurrent_history(total_commits: usize, concurrent_branches: usize) -> Vec<RawCommitNode> {
    assert!(total_commits > concurrent_branches * 3 + 20);
    // Reserve numeric IDs in descending order (row 0 has the largest ID).
    let id_for = |row: usize| format!("{:040x}", total_commits - row);
    let mut commits = Vec::with_capacity(total_commits);

    // Row 0: mainline tip -> row (1 + concurrent_branches * 2).
    let first_main_after_tips = 1 + concurrent_branches * 2;
    commits.push(node(total_commits, vec![id_for(first_main_after_tips)]));

    // Rows 1 ..= 2*concurrent_branches: `concurrent_branches` active 2-commit
    // feature branches, each forking off a distinct mainline commit below.
    for b in 0..concurrent_branches {
        let tip_row = 1 + b * 2;
        let mid_row = tip_row + 1;
        let fork_row = first_main_after_tips + 2 + b;
        commits.push(node(total_commits - tip_row, vec![id_for(mid_row)]));
        commits.push(node(total_commits - mid_row, vec![id_for(fork_row)]));
    }

    // Remaining rows: straight mainline down to root.
    for row in first_main_after_tips..total_commits {
        let parents = if row + 1 < total_commits {
            vec![id_for(row + 1)]
        } else {
            Vec::new()
        };
        commits.push(node(total_commits - row, parents));
    }

    commits
}

#[test]
fn sixteen_lane_saturated_palette_incremental_matches_full_solve() {
    let base_count = 200usize;
    let base_commits = wide_concurrent_history(base_count, 15);
    let base_hint = MainlineHint {
        branch_tips: vec![base_commits[0].id.clone()],
        fallback_tip: None,
    };
    let (base_rows, base_frontier) = LaneSolver::new(12).solve_with_hints_and_frontier(
        base_commits.clone(),
        &base_hint,
        &HashMap::new(),
    );
    let old_mainline_id = base_commits[0].id.as_str();
    let base_session = Arc::new(SolvedGraphSession::with_metadata(
        "gh-wide-base".to_string(),
        SessionKey {
            repo_path: "/parity/wide-16-lane".to_string(),
            view_key: 16,
            graph_token: Some("tok-wide-0".to_string()),
        },
        base_rows.clone(),
        SessionMetadata {
            frontier: Some(base_frontier),
            ..SessionMetadata::default()
        },
    ));

    assert!(
        base_session.max_lane >= 15,
        "fixture must saturate 12-color palette with >= 16 concurrent lanes (got max_lane={})",
        base_session.max_lane
    );
    for row in &base_rows {
        if !row.is_mainline {
            assert_ne!(
                row.color_index, 0,
                "non-mainline commit {} must avoid MAINLINE_COLOR (0) even under palette saturation",
                row.id
            );
        }
    }

    // Case 1: Single-tip mainline advance on a 16-lane saturated-palette session.
    {
        let new_tip = node(base_count + 1, vec![base_commits[0].id.clone()]);
        let prefix = vec![new_tip.clone()];
        let next_hint = MainlineHint {
            branch_tips: vec![new_tip.id.clone()],
            fallback_tip: None,
        };
        let solved = LaneSolver::new(12)
            .solve_incremental_prefix_session(
                &prefix,
                &base_session,
                base_count,
                &next_hint,
                Some(old_mainline_id),
                base_session.metadata.frontier.as_ref(),
            )
            .expect(
                "16-lane mainline advance must converge incrementally under palette saturation",
            );

        let updated = SolvedGraphSession::apply_incremental_prefix(
            Arc::clone(&base_session),
            "gh-wide-main".to_string(),
            base_session.key.clone(),
            solved,
            SessionMetadata::default(),
        )
        .unwrap_or_else(|_| panic!("16-lane apply_incremental_prefix failed"));

        let mut full_commits = Vec::with_capacity(base_count);
        full_commits.push(new_tip);
        full_commits.extend(base_commits.iter().take(base_count - 1).cloned());
        let (full_rows, _) =
            LaneSolver::new(12).solve_with_row_hints(full_commits, &next_hint, &base_rows);
        let fresh = SolvedGraphSession::new(
            "gh-wide-main-fresh".to_string(),
            base_session.key.clone(),
            full_rows,
        );

        assert_rows_and_crossings_match(&updated, &fresh, "16-lane mainline advance");
    }

    // Case 2: New side-branch commit added while all 12 palette slots are in use.
    {
        let fork_parent = base_commits[33].id.clone();
        let side_tip = node(base_count + 2, vec![fork_parent]);
        let prefix = vec![side_tip.clone()];
        let solved = LaneSolver::new(12)
            .solve_incremental_prefix_session(
                &prefix,
                &base_session,
                base_count,
                &base_hint,
                Some(old_mainline_id),
                base_session.metadata.frontier.as_ref(),
            )
            .expect("16-lane new side branch must converge incrementally under palette saturation");

        let updated = SolvedGraphSession::apply_incremental_prefix(
            Arc::clone(&base_session),
            "gh-wide-side".to_string(),
            base_session.key.clone(),
            solved,
            SessionMetadata::default(),
        )
        .unwrap_or_else(|_| panic!("16-lane side-branch apply_incremental_prefix failed"));

        let mut full_commits = Vec::with_capacity(base_count);
        full_commits.push(side_tip);
        full_commits.extend(base_commits.iter().take(base_count - 1).cloned());
        let (full_rows, _) =
            LaneSolver::new(12).solve_with_row_hints(full_commits, &base_hint, &base_rows);
        let fresh = SolvedGraphSession::new(
            "gh-wide-side-fresh".to_string(),
            base_session.key.clone(),
            full_rows,
        );

        assert_rows_and_crossings_match(&updated, &fresh, "16-lane new side branch");
    }
}

fn assert_payloads_equal(
    inc: &waylode_lib::graph::CommitGraphPayload,
    fresh: &waylode_lib::graph::CommitGraphPayload,
    label: &str,
) {
    assert!(!inc.unchanged, "{label}: expected changed payload");
    assert!(
        !inc.window_unchanged,
        "{label}: expected updated window, not window_unchanged"
    );
    assert_eq!(inc.has_more, fresh.has_more, "{label}: has_more mismatch");
    assert_eq!(
        inc.mainline_id, fresh.mainline_id,
        "{label}: mainline_id mismatch"
    );
    assert_eq!(
        inc.mainline_name, fresh.mainline_name,
        "{label}: mainline_name mismatch"
    );
    assert_eq!(inc.notices, fresh.notices, "{label}: notices mismatch");
    assert_eq!(
        inc.rows.len(),
        fresh.rows.len(),
        "{label}: row count mismatch"
    );
    for (idx, (a, b)) in inc.rows.iter().zip(&fresh.rows).enumerate() {
        assert_eq!(a.id, b.id, "{label}: row {idx} id");
        assert_eq!(a.parent_ids, b.parent_ids, "{label}: row {idx} parent_ids");
        assert_eq!(a.lane, b.lane, "{label}: row {idx} lane");
        assert_eq!(
            a.color_index, b.color_index,
            "{label}: row {idx} color_index"
        );
        assert_eq!(
            a.active_lanes, b.active_lanes,
            "{label}: row {idx} active_lanes"
        );
        assert_eq!(
            a.active_lane_colors, b.active_lane_colors,
            "{label}: row {idx} active_lane_colors"
        );
        assert_eq!(
            a.connections, b.connections,
            "{label}: row {idx} connections"
        );
        assert_eq!(
            a.is_mainline, b.is_mainline,
            "{label}: row {idx} is_mainline"
        );
        assert_eq!(a.supernode, b.supernode, "{label}: row {idx} supernode");
        assert_eq!(
            a.collapsed_run, b.collapsed_run,
            "{label}: row {idx} collapsed_run"
        );
    }
}

#[test]
fn coarsened_auto_and_linear_collapse_incremental_splice_match_fresh_load() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().join("condensed-inc");
    std::fs::create_dir_all(&repo).expect("create repo dir");
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.name", "Parity Test"]);
    git(&repo, &["config", "user.email", "parity@example.com"]);

    let total = DEFAULT_COARSEN_THRESHOLD + 200; // 5,200 commits
    fast_import_chain(&repo, total, "main");
    // Pin realistic release boundaries so head/tail condensed spans lie within
    // the bounded head/tail buffers while the 5,200-commit history stays heavily
    // condensed under both CoarsenMode::Auto and LinearRunCollapseOptions::auto().
    git(&repo, &["tag", "release-head", "HEAD~100"]);
    git(&repo, &["tag", "release-mid", "HEAD~400"]);
    git(&repo, &["tag", "release-tail-prev", "HEAD~4800"]);
    git(&repo, &["tag", "release-tail", "HEAD~4950"]);
    grant_trust(&repo);
    std::thread::sleep(Duration::from_secs(3));
    let repo_str = repo.to_string_lossy().to_string();

    let load = |max_commits: usize,
                token: Option<String>,
                coarsen_mode: CoarsenMode,
                collapse_linear: Option<bool>| {
        decode_ipc_payload(
            tauri::async_runtime::block_on(cmd_get_commit_graph(
                repo_str.clone(),
                max_commits,
                None,
                None,
                None,
                None,
                None,
                token,
                Some(coarsen_mode),
                None,
                None,
                None,
                collapse_linear,
                None,
                None,
                None,
                None,
                None,
            ))
            .expect("cmd_get_commit_graph"),
        )
    };

    let mut next_ts: i64 = 1_700_010_000;
    let mut dated_commit = |msg: &str| {
        next_ts += 10;
        let date = format!("{next_ts} +0000");
        let output = Command::new("git")
            .args(["commit", "--allow-empty", "-q", "-m", msg])
            .current_dir(&repo)
            .env("GIT_AUTHOR_NAME", "Parity Test")
            .env("GIT_AUTHOR_EMAIL", "parity@example.com")
            .env("GIT_COMMITTER_NAME", "Parity Test")
            .env("GIT_COMMITTER_EMAIL", "parity@example.com")
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_DATE", &date)
            .output_locked()
            .expect("spawn dated commit");
        assert!(
            output.status.success(),
            "dated commit failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };

    // --- 1. CoarsenMode::Auto (non-truncating): single-tip, non-newest-parent, multi-tip ---
    let initial = load(total + 50, None, CoarsenMode::Auto, Some(false));
    assert!(
        initial.rows.iter().any(|r| r.supernode.is_some()),
        "expected supernode coarsening on {total}-commit repo"
    );
    let mut token = initial.graph_token.clone().expect("initial token");

    // 1a. Single-tip advance on main (must hit incremental splice with ZERO full git log walks)
    dated_commit("coarsen single tip");
    std::thread::sleep(Duration::from_secs(3));
    let walks_before = commit_graph_full_walk_count_for_repo(&repo_str);
    let inc_single = load(total + 50, Some(token), CoarsenMode::Auto, Some(false));
    assert_eq!(
        commit_graph_full_walk_count_for_repo(&repo_str),
        walks_before,
        "coarsen single-tip reload must hit incremental path with zero full git log walks"
    );
    let fresh_single = load(total + 50, None, CoarsenMode::Auto, Some(false));
    assert_payloads_equal(&inc_single, &fresh_single, "coarsen single-tip");
    token = inc_single.graph_token.clone().expect("single-tip token");

    // Verify window_hash parity via a ref-only move on an already-pinned tip.
    git(&repo, &["tag", "tip-alias-1", "HEAD"]);
    std::thread::sleep(Duration::from_secs(3));
    let walks_before = commit_graph_full_walk_count_for_repo(&repo_str);
    let ref_only_1 = load(total + 50, Some(token), CoarsenMode::Auto, Some(false));
    assert_eq!(
        commit_graph_full_walk_count_for_repo(&repo_str),
        walks_before,
        "coarsen ref-only reload must execute zero full git log walks"
    );
    assert!(
        ref_only_1.window_unchanged,
        "window_hash after coarsened single-tip splice must match ref-only check"
    );
    token = ref_only_1.graph_token.clone().expect("ref-only-1 token");

    // 1b. Non-newest-parent advance (new branch off HEAD~15)
    git(&repo, &["checkout", "-q", "-b", "side-branch", "HEAD~15"]);
    dated_commit("side commit 1");
    git(&repo, &["checkout", "-q", "main"]);
    std::thread::sleep(Duration::from_secs(3));
    let walks_before = commit_graph_full_walk_count_for_repo(&repo_str);
    let inc_side = load(total + 50, Some(token), CoarsenMode::Auto, Some(false));
    assert_eq!(
        commit_graph_full_walk_count_for_repo(&repo_str),
        walks_before,
        "coarsen non-newest-parent reload must hit incremental path with zero full git log walks"
    );
    let fresh_side = load(total + 50, None, CoarsenMode::Auto, Some(false));
    assert_payloads_equal(&inc_side, &fresh_side, "coarsen non-newest-parent");

    // 1c. Multi-tip advance (new commit on both main and a new feature branch).
    // Remove `side-branch` first so the uncached `fresh_multi` (which has no
    // prior-row lane hints) assigns the same lane index as the hint-preserving
    // incremental session.
    git(&repo, &["branch", "-D", "side-branch"]);
    std::thread::sleep(Duration::from_secs(3));
    let before_multi = load(total + 50, None, CoarsenMode::Auto, Some(false));
    let multi_tok = before_multi
        .graph_token
        .clone()
        .expect("before-multi token");
    git(&repo, &["branch", "feature-multi", "HEAD~10"]);
    dated_commit("main multi 1");
    git(&repo, &["checkout", "-q", "feature-multi"]);
    dated_commit("feature multi 1");
    git(&repo, &["checkout", "-q", "main"]);
    std::thread::sleep(Duration::from_secs(3));
    let walks_before = commit_graph_full_walk_count_for_repo(&repo_str);
    let inc_multi = load(total + 50, Some(multi_tok), CoarsenMode::Auto, Some(false));
    assert_eq!(
        commit_graph_full_walk_count_for_repo(&repo_str),
        walks_before,
        "coarsen multi-tip reload must hit incremental path with zero full git log walks"
    );
    let fresh_multi = load(total + 50, None, CoarsenMode::Auto, Some(false));
    assert_payloads_equal(&inc_multi, &fresh_multi, "coarsen multi-tip");

    // Verify windowed (`viewport_rows: Some(250)`) Auto condensation and `crossing_edges` parity.
    let load_windowed = |max_commits: usize,
                         token: Option<String>,
                         coarsen_mode: CoarsenMode,
                         collapse_linear: Option<bool>| {
        decode_ipc_payload(
            tauri::async_runtime::block_on(cmd_get_commit_graph(
                repo_str.clone(),
                max_commits,
                None,
                None,
                None,
                None,
                None,
                token,
                Some(coarsen_mode),
                None,
                None,
                None,
                collapse_linear,
                None,
                Some(250),
                None,
                None,
                None,
            ))
            .expect("cmd_get_commit_graph windowed"),
        )
    };
    let win_init = load_windowed(total + 50, None, CoarsenMode::Auto, Some(false));
    let win_total = win_init.total_rows.expect("windowed total_rows");
    assert!(
        win_total < total,
        "windowed Auto coarsen must condense long history ({win_total} < {total})"
    );
    let win_tok = win_init.graph_token.clone().expect("windowed token");
    dated_commit("windowed tip");
    std::thread::sleep(Duration::from_secs(3));
    let walks_before = commit_graph_full_walk_count_for_repo(&repo_str);
    let win_inc = load_windowed(total + 50, Some(win_tok), CoarsenMode::Auto, Some(false));
    assert_eq!(
        commit_graph_full_walk_count_for_repo(&repo_str),
        walks_before,
        "windowed coarsened reload must hit incremental path with zero full git log walks"
    );
    let check_start = win_inc.total_rows.unwrap_or(1) / 2;
    let inc_handle = win_inc.handle.clone().expect("inc handle");
    let inc_slice = commit_graph_slice(&inc_handle, check_start, 64).expect("inc slice");
    let win_fresh = load_windowed(total + 50, None, CoarsenMode::Auto, Some(false));
    assert_eq!(win_inc.total_rows, win_fresh.total_rows);
    let fresh_handle = win_fresh.handle.clone().expect("fresh handle");
    let fresh_slice = commit_graph_slice(&fresh_handle, check_start, 64).expect("fresh slice");
    assert_eq!(
        inc_slice.crossing_edges, fresh_slice.crossing_edges,
        "windowed coarsened incremental crossing_edges must match fresh load"
    );

    // --- 2. CoarsenMode::Auto with max_commits tail truncation ---
    let trunc_cap = DEFAULT_COARSEN_THRESHOLD + 50; // 5,050 < total
    let trunc_init = load(trunc_cap, None, CoarsenMode::Auto, Some(false));
    assert!(trunc_init.has_more, "expected has_more at trunc_cap");
    let trunc_tok = trunc_init.graph_token.clone().expect("trunc initial token");

    dated_commit("trunc advance 1");
    dated_commit("trunc advance 2");
    std::thread::sleep(Duration::from_secs(3));
    let walks_before = commit_graph_full_walk_count_for_repo(&repo_str);
    let inc_trunc = load(trunc_cap, Some(trunc_tok), CoarsenMode::Auto, Some(false));
    assert_eq!(
        commit_graph_full_walk_count_for_repo(&repo_str),
        walks_before,
        "coarsen max_commits truncation reload must hit incremental path with zero full git log walks"
    );
    let fresh_trunc = load(trunc_cap, None, CoarsenMode::Auto, Some(false));
    assert_payloads_equal(&inc_trunc, &fresh_trunc, "coarsen max_commits truncation");

    // --- 3. LinearRunCollapseOptions::auto() (CoarsenMode::Off) with max_commits truncation ---
    git(&repo, &["branch", "-D", "feature-multi"]);
    std::thread::sleep(Duration::from_secs(3));
    let lin_init = load(trunc_cap, None, CoarsenMode::Off, None);
    assert!(
        lin_init.rows.iter().any(|r| r.collapsed_run.is_some()),
        "expected linear-run collapsing when CoarsenMode::Off"
    );
    let lin_tok = lin_init.graph_token.clone().expect("linear initial token");

    git(&repo, &["branch", "linear-side", "HEAD~10"]);
    dated_commit("linear advance 1");
    git(&repo, &["checkout", "-q", "linear-side"]);
    dated_commit("linear side 1");
    git(&repo, &["checkout", "-q", "main"]);
    std::thread::sleep(Duration::from_secs(3));
    let walks_before = commit_graph_full_walk_count_for_repo(&repo_str);
    let inc_lin = load(trunc_cap, Some(lin_tok), CoarsenMode::Off, None);
    assert_eq!(
        commit_graph_full_walk_count_for_repo(&repo_str),
        walks_before,
        "linear-collapse multi-tip + truncation reload must hit incremental path with zero full git log walks"
    );
    let fresh_lin = load(trunc_cap, None, CoarsenMode::Off, None);
    assert_payloads_equal(
        &inc_lin,
        &fresh_lin,
        "linear-collapse multi-tip + truncation",
    );
}

#[test]
fn coarsened_incremental_falls_back_cleanly_on_deep_interior_pin_and_amend() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().join("condensed-fallback");
    std::fs::create_dir_all(&repo).expect("create repo dir");
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.name", "Parity Test"]);
    git(&repo, &["config", "user.email", "parity@example.com"]);

    let total = DEFAULT_COARSEN_THRESHOLD + 200; // 5,200 commits
    fast_import_chain(&repo, total, "main");
    grant_trust(&repo);
    std::thread::sleep(Duration::from_secs(3));
    let repo_str = repo.to_string_lossy().to_string();

    let load = |token: Option<String>| {
        decode_ipc_payload(
            tauri::async_runtime::block_on(cmd_get_commit_graph(
                repo_str.clone(),
                total + 50,
                None,
                None,
                None,
                None,
                None,
                token,
                Some(CoarsenMode::Auto),
                None,
                None,
                None,
                Some(false),
                None,
                None,
                None,
                None,
                None,
            ))
            .expect("cmd_get_commit_graph"),
        )
    };

    let initial = load(None);
    let tok0 = initial.graph_token.clone().expect("initial token");

    // Fallback 1: Pin a tag deep inside the collapsed span (HEAD~4000, below
    // HEAD_RAW_BUFFER_CAPACITY = 3072) AND add a new commit on main.
    git(&repo, &["tag", "deep-interior-pin", "HEAD~4000"]);
    git(
        &repo,
        &["commit", "--allow-empty", "-m", "commit with deep pin"],
    );
    std::thread::sleep(Duration::from_secs(3));

    let walks_before = commit_graph_full_walk_count_for_repo(&repo_str);
    let after_deep_pin = load(Some(tok0));
    assert_eq!(
        commit_graph_full_walk_count_for_repo(&repo_str),
        walks_before + 1,
        "deep interior pin must fall back to a full walk"
    );
    let fresh_deep_pin = load(None);
    assert_payloads_equal(
        &after_deep_pin,
        &fresh_deep_pin,
        "deep interior pin fallback",
    );
    let tok1 = after_deep_pin.graph_token.clone().expect("deep-pin token");

    // Fallback 2: Rewrite history via `git commit --amend` on main.
    git(
        &repo,
        &["commit", "--amend", "--allow-empty", "-m", "amended tip"],
    );
    std::thread::sleep(Duration::from_secs(3));

    let walks_before = commit_graph_full_walk_count_for_repo(&repo_str);
    let after_amend = load(Some(tok1));
    assert_eq!(
        commit_graph_full_walk_count_for_repo(&repo_str),
        walks_before + 1,
        "history rewrite via amend must fall back to a full walk"
    );
    let fresh_amend = load(None);
    assert_payloads_equal(&after_amend, &fresh_amend, "amend rewrite fallback");
    assert!(
        after_amend.graph_token.is_some(),
        "fallback after amend must issue a valid token"
    );
}
