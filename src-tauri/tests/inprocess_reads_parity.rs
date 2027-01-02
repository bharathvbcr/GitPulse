// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Parity and fallback integration tests for in-process divergence, tag
//! listing, and unfiltered topological commit-history paging.

mod common;

use std::path::Path;
use std::process::Command;

use tempfile::TempDir;
use waylode_lib::engine::git_reader::{GitReader, HistoryWalkFilter};
use waylode_lib::engine::worktree::{list_worktrees, measure_main_divergence, WorktreeDivergence};
use waylode_lib::graph::{GraphOrder, RawCommitNode, RefScope, UNKNOWN_PARENT};
use waylode_lib::procguard::LockedSpawn;

fn git_stdout_env(cwd: &Path, args: &[&str], envs: &[(&str, &str)]) -> String {
    let mut cmd = Command::new("git");
    cmd.args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Test User")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test User")
        .env("GIT_COMMITTER_EMAIL", "test@example.com");
    for &(k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output_locked().expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn git_stdout(cwd: &Path, args: &[&str]) -> String {
    git_stdout_env(cwd, args, &[])
}

fn init_repo() -> TempDir {
    common::unmetered_spawns();
    let dir = TempDir::new().expect("tempdir");
    common::run_git(dir.path(), &["init", "-q", "-b", "main"]);
    common::run_git(dir.path(), &["config", "commit.gpgsign", "false"]);
    dir
}

fn commit_at(cwd: &Path, file: &str, content: &str, msg: &str, ts: i64) {
    std::fs::write(cwd.join(file), content).expect("write file");
    common::run_git(cwd, &["add", "-A"]);
    let date = format!("@{ts} +0000");
    git_stdout_env(
        cwd,
        &["commit", "-q", "-m", msg],
        &[("GIT_AUTHOR_DATE", &date), ("GIT_COMMITTER_DATE", &date)],
    );
}

fn git_log_reference(cwd: &Path, extra_args: &[&str]) -> Vec<RawCommitNode> {
    let mut args = vec![
        "log",
        "--topo-order",
        "--format=format:%H%x01%P%x01%ct%x01%s%x01%an%x01%ae%x00",
    ];
    args.extend_from_slice(extra_args);
    let stdout = git_stdout(cwd, &args);
    let mut out = Vec::new();
    for record in stdout.split('\x00') {
        let record = record.trim_matches('\n');
        if record.is_empty() {
            continue;
        }
        let mut head = record.splitn(3, '\x01');
        let id = head.next().unwrap().trim().to_string();
        let parent_str = head.next().unwrap_or("");
        let parent_ids = if parent_str.is_empty() {
            Vec::new()
        } else {
            parent_str.split_whitespace().map(String::from).collect()
        };
        let core = head.next().unwrap_or("");
        let mut tail = core.rsplitn(3, '\x01');
        let author_email = tail.next().unwrap_or("").to_string();
        let author_name = tail.next().unwrap_or("").to_string();
        let mut stamp_and_summary = tail.next().unwrap_or("").splitn(2, '\x01');
        let timestamp = stamp_and_summary
            .next()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let summary = stamp_and_summary.next().unwrap_or("").to_string();
        out.push(RawCommitNode {
            id,
            parent_ids,
            timestamp,
            author_name,
            author_email,
            summary,
        });
    }
    out
}

#[test]
fn history_parity_linear_octopus_crisscross_identical_timestamps_and_worktrees() {
    let dir = init_repo();
    let p = dir.path();

    // Linear root
    commit_at(p, "a.txt", "root\n", "root commit", 1_700_001_000);

    // Three branches for criss-cross + octopus merge
    common::run_git(p, &["checkout", "-q", "-b", "p1"]);
    commit_at(p, "p1.txt", "1\n", "p1-1", 1_700_002_000);

    common::run_git(p, &["checkout", "-q", "main"]);
    common::run_git(p, &["checkout", "-q", "-b", "p2"]);
    commit_at(p, "p2.txt", "1\n", "p2-1", 1_700_002_500);

    common::run_git(p, &["checkout", "-q", "main"]);
    common::run_git(p, &["checkout", "-q", "-b", "p3"]);
    commit_at(p, "p3.txt", "1\n", "p3-1", 1_700_002_200);

    // Criss-cross merge between p1 and p2
    common::run_git(p, &["checkout", "-q", "p1"]);
    git_stdout_env(
        p,
        &["merge", "-q", "--no-ff", "p2", "-m", "cc-p1-merges-p2"],
        &[
            ("GIT_AUTHOR_DATE", "@1700003000 +0000"),
            ("GIT_COMMITTER_DATE", "@1700003000 +0000"),
        ],
    );
    common::run_git(p, &["checkout", "-q", "p2"]);
    git_stdout_env(
        p,
        &["merge", "-q", "--no-ff", "p1~1", "-m", "cc-p2-merges-p1"],
        &[
            ("GIT_AUTHOR_DATE", "@1700003100 +0000"),
            ("GIT_COMMITTER_DATE", "@1700003100 +0000"),
        ],
    );

    // Octopus merge on main combining p1, p2, p3
    common::run_git(p, &["checkout", "-q", "main"]);
    commit_at(p, "m.txt", "1\n", "m-1", 1_700_002_800);
    git_stdout_env(
        p,
        &["merge", "-q", "--no-ff", "p1", "p2", "p3", "-m", "octopus"],
        &[
            ("GIT_AUTHOR_DATE", "@1700004000 +0000"),
            ("GIT_COMMITTER_DATE", "@1700004000 +0000"),
        ],
    );

    // Identical timestamps on multiple branch tips
    for name in ["zeta", "alpha", "mid"] {
        common::run_git(p, &["checkout", "-q", "-b", name, "main"]);
        commit_at(
            p,
            &format!("{name}.txt"),
            name,
            &format!("tip-{name}\nsecond line\n\nbody"),
            1_700_005_000,
        );
    }
    common::run_git(p, &["checkout", "-q", "main"]);

    // Annotated tag on an older commit
    git_stdout_env(
        p,
        &["tag", "-a", "-m", "release v1\nnotes", "v1.0", "p1~1"],
        &[("GIT_COMMITTER_DATE", "@1700005500 +0000")],
    );

    // Linked worktree on a detached HEAD with its own commit
    let wt_parent = TempDir::new().expect("wt tempdir");
    let wt_path = wt_parent.path().join("detached-wt");
    common::run_git(
        p,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            wt_path.to_str().unwrap(),
            "main",
        ],
    );
    commit_at(&wt_path, "wt.txt", "wt\n", "wt-detached", 1_700_006_000);

    let repo_str = p.to_str().unwrap();

    // Full page parity for RefScope::All
    let expected_all = git_log_reference(p, &["--all"]);
    let actual_all =
        GitReader::read_commit_history_paged(repo_str, 0, 200, None, None, RefScope::All)
            .expect("read_commit_history_paged All");
    assert_eq!(actual_all, expected_all);

    // Pagination parity (skip + count)
    let expected_page = git_log_reference(p, &["--skip=3", "-n5", "--all"]);
    let actual_page =
        GitReader::read_commit_history_paged(repo_str, 3, 5, None, None, RefScope::All)
            .expect("read_commit_history_paged slice");
    assert_eq!(actual_page, expected_page);

    // Full page parity for RefScope::Named
    let expected_named = git_log_reference(
        p,
        &[
            "--ignore-missing",
            "HEAD",
            "--branches",
            "--remotes",
            "--tags",
        ],
    );
    let actual_named =
        GitReader::read_commit_history_paged(repo_str, 0, 200, None, None, RefScope::Named)
            .expect("read_commit_history_paged Named");
    assert_eq!(actual_named, expected_named);
}

#[test]
fn tag_listing_parity_lightweight_annotated_tiebreaking_and_divergence() {
    let dir = init_repo();
    let p = dir.path();

    commit_at(p, "a.txt", "1\n", "base commit", 1_700_001_000);
    commit_at(p, "a.txt", "2\n", "main tip", 1_700_002_000);

    common::run_git(p, &["checkout", "-q", "-b", "feat", "HEAD~1"]);
    commit_at(p, "f.txt", "1\n", "feat commit", 1_700_002_000);
    common::run_git(p, &["checkout", "-q", "main"]);

    // Lightweight tags with identical creatordate
    common::run_git(p, &["tag", "z-light", "main"]);
    common::run_git(p, &["tag", "a-light", "main"]);

    // Annotated tags with multi-line subjects and different creatordates
    git_stdout_env(
        p,
        &[
            "tag",
            "-a",
            "-m",
            "anno line 1\nline 2\n\nbody paragraph",
            "b-anno",
            "feat",
        ],
        &[("GIT_COMMITTER_DATE", "@1700002000 +0000")],
    );
    git_stdout_env(
        p,
        &["tag", "-a", "-m", "older release", "c-older", "main~1"],
        &[("GIT_COMMITTER_DATE", "@1700001500 +0000")],
    );

    let base_oid = git_stdout(p, &["rev-parse", "main"]).trim().to_string();
    let format = format!(
        "--format=%(refname:short)%00%(objectname)%00%(contents:subject)%00%(*objectname)%00%(ahead-behind:{base_oid})"
    );
    let git_out = git_stdout(p, &["tag", "-l", "--sort=-creatordate", &format]);
    let expected: Vec<(String, String, Option<String>, usize, usize)> = git_out
        .lines()
        .map(|line| {
            let parts: Vec<&str> = line.split('\0').collect();
            let peeled = parts[3].trim();
            let commit_id = if peeled.is_empty() { parts[1] } else { peeled };
            let mut ab = parts[4].split_whitespace();
            let ahead: usize = ab.next().unwrap().parse().unwrap();
            let behind: usize = ab.next().unwrap().parse().unwrap();
            let msg = (!parts[2].is_empty()).then(|| parts[2].to_string());
            (
                parts[0].to_string(),
                commit_id.to_string(),
                msg,
                ahead,
                behind,
            )
        })
        .collect();

    let tag_list = GitReader::list_tags(p.to_str().unwrap()).expect("list_tags");
    let actual: Vec<(String, String, Option<String>, usize, usize)> = tag_list
        .tags
        .iter()
        .map(|t| {
            assert_eq!(t.compared_to.as_deref(), Some("main"));
            (
                t.name.clone(),
                t.commit_id.clone(),
                t.message.clone(),
                t.commits_ahead_of_base,
                t.commits_behind_base,
            )
        })
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn divergence_parity_measure_main_divergence_and_worktrees() {
    let dir = init_repo();
    let p = dir.path();

    commit_at(p, "a.txt", "1\n", "c1", 1_700_001_000);
    commit_at(p, "a.txt", "2\n", "c2", 1_700_002_000);

    common::run_git(p, &["checkout", "-q", "-b", "diverged", "HEAD~1"]);
    commit_at(p, "d.txt", "1\n", "d1", 1_700_003_000);
    commit_at(p, "d.txt", "2\n", "d2", 1_700_004_000);
    common::run_git(p, &["checkout", "-q", "main"]);

    // Verify measure_main_divergence (calls divergence_from -> gix_pool::ahead_behind_revs)
    assert_eq!(
        measure_main_divergence(p, Some("main")),
        Some(WorktreeDivergence {
            ahead: 0,
            behind: 0
        })
    );
    assert_eq!(
        measure_main_divergence(p, Some("diverged")),
        Some(WorktreeDivergence {
            ahead: 2,
            behind: 1
        })
    );

    // Add a linked worktree on `diverged` and verify list_worktrees reports identical divergence
    let wt_parent = TempDir::new().expect("wt tempdir");
    let wt_path = wt_parent.path().join("wt-diverged");
    common::run_git(
        p,
        &[
            "worktree",
            "add",
            "-q",
            wt_path.to_str().unwrap(),
            "diverged",
        ],
    );
    let wts = list_worktrees(p.to_str().unwrap()).expect("list_worktrees");
    let wt = wts
        .iter()
        .find(|w| w.branch.as_deref() == Some("diverged"))
        .expect("diverged worktree");
    assert_eq!(
        wt.main_divergence,
        Some(WorktreeDivergence {
            ahead: 2,
            behind: 1
        })
    );
}

#[test]
fn fallbacks_filtered_shallow_grafts_and_replace_refs() {
    // 1. Filtered history queries route cleanly to git_cli
    let dir = init_repo();
    let p = dir.path();
    let path_str = p.to_str().unwrap();

    commit_at(p, "alpha.txt", "needle-one\n", "first alpha", 1_700_001_000);
    commit_at(p, "beta.txt", "other\n", "second beta", 1_700_002_000);

    let grep_filter = HistoryWalkFilter {
        grep: Some("alpha"),
        ..HistoryWalkFilter::default()
    };
    let by_grep = GitReader::read_commit_history_paged_with_refs(
        path_str,
        0,
        50,
        None,
        &grep_filter,
        RefScope::All,
        None,
    )
    .expect("grep filter");
    assert_eq!(by_grep.len(), 1);
    assert_eq!(by_grep[0].summary, "first alpha");

    let pickaxe_filter = HistoryWalkFilter {
        pickaxe_string: Some("needle-one"),
        ..HistoryWalkFilter::default()
    };
    let by_pickaxe = GitReader::read_commit_history_paged_with_refs(
        path_str,
        0,
        50,
        None,
        &pickaxe_filter,
        RefScope::All,
        None,
    )
    .expect("pickaxe filter");
    assert_eq!(by_pickaxe.len(), 1);
    assert_eq!(by_pickaxe[0].summary, "first alpha");

    let date_order = HistoryWalkFilter {
        order: GraphOrder::Date,
        ..HistoryWalkFilter::default()
    };
    let by_date = GitReader::read_commit_history_paged_with_refs(
        path_str,
        0,
        50,
        None,
        &date_order,
        RefScope::All,
        None,
    )
    .expect("date order");
    assert_eq!(by_date.len(), 2);

    // 2. Replace refs fall back to git_cli and honor replacement
    let c2 = git_stdout(p, &["rev-parse", "HEAD"]).trim().to_string();
    let c1 = git_stdout(p, &["rev-parse", "HEAD~1"]).trim().to_string();
    let raw_c2 = git_stdout(p, &["cat-file", "commit", &c2]);
    let replaced_body = raw_c2.replace("second beta", "replaced beta");
    let mut hash_cmd = Command::new("git");
    hash_cmd
        .args(["hash-object", "-t", "commit", "-w", "--stdin"])
        .current_dir(p)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped());
    let mut child = hash_cmd.spawn_locked().expect("spawn hash-object");
    use std::io::Write;
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(replaced_body.as_bytes())
        .unwrap();
    let out = child.wait_with_output().expect("wait hash-object");
    assert!(out.status.success());
    let replacement_oid = String::from_utf8_lossy(&out.stdout).trim().to_string();
    common::run_git(p, &["replace", &c2, &replacement_oid]);

    let with_replace =
        GitReader::read_commit_history_paged(path_str, 0, 50, None, None, RefScope::All)
            .expect("replace history");
    assert_eq!(with_replace[0].summary, "replaced beta");
    common::run_git(p, &["replace", "-d", &c2]);

    // 3. Grafts fall back to git_cli and honor grafted parentless commit
    let grafts_path = p.join(".git/info/grafts");
    std::fs::write(&grafts_path, format!("{c2}\n")).expect("write grafts");
    let with_graft =
        GitReader::read_commit_history_paged(path_str, 0, 50, None, None, RefScope::All)
            .expect("graft history");
    assert_eq!(with_graft.len(), 1);
    assert_eq!(with_graft[0].id, c2);
    assert!(with_graft[0].parent_ids.is_empty());
    std::fs::remove_file(&grafts_path).expect("remove grafts");

    // 4. Shallow repo falls back to git_cli and preserves mark_shallow_boundary
    let shallow_dir = TempDir::new().expect("shallow tempdir");
    let shallow_path = shallow_dir.path().join("clone");
    let file_url = format!("file://{}", p.display());
    common::run_git(
        shallow_dir.path(),
        &[
            "clone",
            "-q",
            "--depth=1",
            &file_url,
            shallow_path.to_str().unwrap(),
        ],
    );
    common::trust_repo(&shallow_path);
    let shallow_history = GitReader::read_commit_history_paged(
        shallow_path.to_str().unwrap(),
        0,
        50,
        None,
        None,
        RefScope::All,
    )
    .expect("shallow history");
    assert_eq!(shallow_history.len(), 1);
    assert_eq!(shallow_history[0].id, c2);
    assert_eq!(
        shallow_history[0].parent_ids,
        vec![UNKNOWN_PARENT.to_string()]
    );
    let _ = c1;
}
