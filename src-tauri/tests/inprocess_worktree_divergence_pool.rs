// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! End-to-end parity and concurrency tests for:
//! - in-process worktree listing (`read_worktree_entries` via `list_worktrees_lite`),
//! - batched committed divergence (`committed_divergence_for_path` and
//!   `committed_divergence_for_repo`), and
//! - lock-free `gix_pool::open_repo` validation and invalidation.

mod common;

use std::collections::{BTreeSet, HashSet};
use std::path::Path;
use std::process::Command;
use std::time::Duration;
#[cfg(unix)]
use waylode_lib::engine::worktree::{list_worktrees_lite, WorktreeInfo};
use waylode_lib::insights::merge_conflicts::{
    committed_divergence_for_path, committed_divergence_for_repo,
};
use waylode_lib::procguard::LockedSpawn;

fn git_stdout(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output_locked()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
struct CliWorktree {
    path: String,
    head: String,
    branch: Option<String>,
    is_bare: bool,
    is_detached: bool,
    is_locked: bool,
    is_prunable: bool,
}

#[cfg(unix)]
fn cli_worktrees(repo: &Path) -> Vec<CliWorktree> {
    let raw = git_stdout(repo, &["worktree", "list", "--porcelain", "-z"]);
    let mut out = Vec::new();
    let mut cur: Option<CliWorktree> = None;
    let flush = |cur: &mut Option<CliWorktree>, out: &mut Vec<CliWorktree>| {
        if let Some(entry) = cur.take() {
            if !entry.path.is_empty() {
                out.push(entry);
            }
        }
    };
    for field in raw.split('\0') {
        if field.is_empty() {
            flush(&mut cur, &mut out);
            continue;
        }
        let (k, v) = field.split_once(' ').unwrap_or((field, ""));
        if k == "worktree" {
            flush(&mut cur, &mut out);
            cur = Some(CliWorktree {
                path: v.to_string(),
                head: String::new(),
                branch: None,
                is_bare: false,
                is_detached: false,
                is_locked: false,
                is_prunable: false,
            });
            continue;
        }
        let Some(entry) = cur.as_mut() else {
            continue;
        };
        match k {
            "HEAD" => entry.head = v.to_string(),
            "branch" => entry.branch = Some(v.strip_prefix("refs/heads/").unwrap_or(v).to_string()),
            "detached" => entry.is_detached = true,
            "bare" => entry.is_bare = true,
            "locked" => entry.is_locked = true,
            "prunable" => entry.is_prunable = true,
            _ => {}
        }
    }
    flush(&mut cur, &mut out);
    out
}

#[cfg(unix)]
fn project(list: &[WorktreeInfo]) -> Vec<CliWorktree> {
    list.iter()
        .map(|w| CliWorktree {
            path: w.path.clone(),
            head: w.head.clone(),
            branch: w.branch.clone(),
            is_bare: w.is_bare,
            is_detached: w.is_detached,
            is_locked: w.is_locked,
            is_prunable: w.is_prunable,
        })
        .collect()
}

#[cfg(unix)]
#[test]
fn in_process_worktree_listing_matches_git_cli_for_all_states_and_special_paths() {
    common::unmetered_spawns();
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canon");

    // 1. Unborn repo
    let unborn = root.join("unborn");
    std::fs::create_dir(&unborn).unwrap();
    common::run_git(&unborn, &["init", "-q", "-b", "main"]);
    let got_unborn = list_worktrees_lite(unborn.to_str().unwrap()).expect("unborn list");
    assert_eq!(project(&got_unborn), cli_worktrees(&unborn));

    // 2. Full matrix: main, detached, locked, locked-missing, prunable, relative, special chars
    let main = root.join("main");
    std::fs::create_dir(&main).unwrap();
    common::run_git(&main, &["init", "-q", "-b", "main"]);
    common::run_git(&main, &["commit", "-q", "--allow-empty", "-m", "init"]);

    let det = root.join("det");
    let lock_ok = root.join("lock-ok");
    let lock_gone = root.join("lock-gone");
    let gone = root.join("gone");
    let rel = root.join("rel");
    let trail_space = root.join("trail ");
    let newline = root.join("new\nline");

    common::run_git(
        &main,
        &["worktree", "add", "-q", "--detach", det.to_str().unwrap()],
    );
    common::run_git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "lock-ok",
            lock_ok.to_str().unwrap(),
        ],
    );
    common::run_git(&main, &["worktree", "lock", lock_ok.to_str().unwrap()]);
    common::run_git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "lock-gone",
            lock_gone.to_str().unwrap(),
        ],
    );
    common::run_git(&main, &["worktree", "lock", lock_gone.to_str().unwrap()]);
    std::fs::remove_dir_all(&lock_gone).unwrap();
    common::run_git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "gone",
            gone.to_str().unwrap(),
        ],
    );
    std::fs::remove_dir_all(&gone).unwrap();
    common::run_git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "--relative-paths",
            "-b",
            "rel",
            rel.to_str().unwrap(),
        ],
    );
    common::run_git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "sp",
            trail_space.to_str().unwrap(),
        ],
    );
    common::run_git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "nl",
            newline.to_str().unwrap(),
        ],
    );

    let got_main = list_worktrees_lite(main.to_str().unwrap()).expect("main list");
    assert_eq!(project(&got_main), cli_worktrees(&main));

    let got_linked = list_worktrees_lite(det.to_str().unwrap()).expect("linked list");
    assert_eq!(project(&got_linked), cli_worktrees(&det));

    // 3. Bare repo + linked worktree
    let bare = root.join("bare.git");
    std::fs::create_dir(&bare).unwrap();
    common::run_git(&bare, &["init", "-q", "--bare", "-b", "main"]);
    common::run_git(&main, &["push", "-q", bare.to_str().unwrap(), "main"]);
    let bw1 = root.join("bw1");
    common::run_git(
        &bare,
        &["worktree", "add", "-q", "-b", "bw1", bw1.to_str().unwrap()],
    );
    let got_bare = list_worktrees_lite(bare.to_str().unwrap()).expect("bare list");
    assert_eq!(project(&got_bare), cli_worktrees(&bare));
    let got_bare_linked = list_worktrees_lite(bw1.to_str().unwrap()).expect("bare linked list");
    assert_eq!(project(&got_bare_linked), cli_worktrees(&bw1));
}

#[test]
fn batched_committed_divergence_matches_cli_oracle_across_multiple_bases() {
    common::unmetered_spawns();
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = waylode_lib::engine::process::canonicalize_plain(tmp.path()).expect("canon");
    let main = root.join("main");
    std::fs::create_dir(&main).unwrap();
    common::run_git(&main, &["init", "-q", "-b", "main"]);
    common::trust_repo(&main);

    std::fs::write(main.join("shared.txt"), "l1\nl2\nl3\nl4\nl5\n").unwrap();
    std::fs::write(main.join("early.txt"), "v0\n").unwrap();
    common::run_git(&main, &["add", "-A"]);
    common::run_git(&main, &["commit", "-q", "-m", "base0"]);
    let base0 = git_stdout(&main, &["rev-parse", "HEAD"]).trim().to_string();

    std::fs::write(main.join("early.txt"), "v1\n").unwrap();
    common::run_git(&main, &["add", "early.txt"]);
    common::run_git(&main, &["commit", "-q", "-m", "base1"]);
    let base1 = git_stdout(&main, &["rev-parse", "HEAD"]).trim().to_string();

    std::fs::write(main.join("shared.txt"), "MAIN1\nl2\nl3\nl4\nl5\n").unwrap();
    std::fs::write(main.join("early.txt"), "v2\n").unwrap();
    common::run_git(&main, &["add", "-A"]);
    common::run_git(&main, &["commit", "-q", "-m", "main edit"]);

    // Sibling 1: direct conflict on shared.txt
    let wt_conflict = root.join("wt-conflict");
    common::run_git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "conflict",
            wt_conflict.to_str().unwrap(),
            &base1,
        ],
    );
    std::fs::write(wt_conflict.join("shared.txt"), "CONF1\nl2\nl3\nl4\nl5\n").unwrap();
    common::run_git(&wt_conflict, &["add", "-A"]);
    common::run_git(&wt_conflict, &["commit", "-q", "-m", "conflict"]);

    // Sibling 2: non-conflicting overlap on shared.txt
    let wt_overlap = root.join("wt-overlap");
    common::run_git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "overlap",
            wt_overlap.to_str().unwrap(),
            &base1,
        ],
    );
    std::fs::write(wt_overlap.join("shared.txt"), "l1\nl2\nl3\nl4\nSIB5\n").unwrap();
    common::run_git(&wt_overlap, &["add", "-A"]);
    common::run_git(&wt_overlap, &["commit", "-q", "-m", "overlap"]);

    // Sibling 3: branched from base0, edits early.txt (conflict)
    let wt_early = root.join("wt-early");
    common::run_git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "early",
            wt_early.to_str().unwrap(),
            &base0,
        ],
    );
    std::fs::write(wt_early.join("early.txt"), "early-edit\n").unwrap();
    common::run_git(&wt_early, &["add", "-A"]);
    common::run_git(&wt_early, &["commit", "-q", "-m", "early"]);

    // Sibling 4: ancestor of main (should not be reported)
    let wt_anc = root.join("wt-anc");
    common::run_git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "anc",
            wt_anc.to_str().unwrap(),
            &base0,
        ],
    );

    // Sibling 5: disjoint
    let wt_disjoint = root.join("wt-disjoint");
    common::run_git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "disjoint",
            wt_disjoint.to_str().unwrap(),
            &base1,
        ],
    );
    std::fs::write(wt_disjoint.join("other.txt"), "other\n").unwrap();
    common::run_git(&wt_disjoint, &["add", "-A"]);
    common::run_git(&wt_disjoint, &["commit", "-q", "-m", "disjoint"]);

    let main_str = main.to_str().unwrap();
    let budget = Duration::from_secs(10);

    // Path scan on shared.txt: conflict + overlap only.
    let path_scan = committed_divergence_for_path(main_str, &main, "shared.txt", budget);
    assert!(path_scan.ok, "{path_scan:?}");
    let branches: BTreeSet<(&str, bool)> = path_scan
        .diverged
        .iter()
        .map(|d| (d.branch.as_str(), d.merge_conflict))
        .collect();
    assert_eq!(
        branches,
        BTreeSet::from([("conflict", true), ("overlap", false)])
    );

    // Path scan on untouched.txt: clean.
    let clean_scan = committed_divergence_for_path(main_str, &main, "untouched.txt", budget);
    assert!(clean_scan.ok && clean_scan.diverged.is_empty());

    // Repo scan: conflict (shared.txt), overlap (shared.txt), early (early.txt).
    let repo_scan = committed_divergence_for_repo(main_str, &main, None, budget);
    assert!(repo_scan.ok, "{repo_scan:?}");
    let repo_map: BTreeSet<(&str, Vec<&str>, bool)> = repo_scan
        .diverged
        .iter()
        .map(|d| {
            (
                d.branch.as_str(),
                d.paths.iter().map(String::as_str).collect(),
                d.merge_conflict,
            )
        })
        .collect();
    assert_eq!(
        repo_map,
        BTreeSet::from([
            ("conflict", vec!["shared.txt"], true),
            ("overlap", vec!["shared.txt"], false),
            ("early", vec!["early.txt"], true),
        ])
    );

    // Repo scan with paths_filter = {early.txt}: `overlap` (shared.txt, no merge conflict)
    // is filtered out, leaving `conflict` (merge_conflict=true, paths=[]) and `early` (paths=[early.txt]).
    let filter: HashSet<String> = ["early.txt".to_string()].into_iter().collect();
    let filtered = committed_divergence_for_repo(main_str, &main, Some(&filter), budget);
    assert!(filtered.ok, "{filtered:?}");
    assert_eq!(filtered.diverged.len(), 2);
    let early_entry = filtered
        .diverged
        .iter()
        .find(|d| d.branch == "early")
        .expect("early");
    assert_eq!(early_entry.paths, vec!["early.txt"]);
}
