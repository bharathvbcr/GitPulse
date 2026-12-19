// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Integration stress suite for the storage scanner (`crate::storage`).
//!
//! These tests build real repositories on disk and attack the scanner with
//! everything a hostile or merely enormous checkout can offer: symlink loops,
//! permission walls, unicode paths, huge fanouts, linked worktrees, and
//! concurrent scans. The invariant under attack is always the same: the scan
//! either returns an honest report or an honest error — never a hang, never
//! silently-lying totals.

#![cfg(unix)]

use waylode_lib::procguard::LockedSpawn;
mod common;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use waylode_lib::storage::{scan_storage, ReclaimConfidence, ReclaimSafety};

static UNIQUE: AtomicUsize = AtomicUsize::new(0);

struct TempRepo {
    root: PathBuf,
    _guard: tempfile::TempDir,
}

impl TempRepo {
    fn new() -> Self {
        // The suite shares one process gate. Leaving the production rate on
        // makes a parallel run defer `git worktree` and report a complete
        // fixture as truncated — the gate's own tests cover that refusal.
        waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
        let guard = tempfile::tempdir().expect("tempdir");
        let root = guard.path().join("repo");
        fs::create_dir_all(&root).unwrap();
        let repo = Self {
            root,
            _guard: guard,
        };
        repo.git(&["init", "-q", "-b", "main"]);
        common::trust_repo(&repo.root);
        repo.git(&["config", "user.email", "stress@example.com"]);
        repo.git(&["config", "user.name", "Stress Test"]);
        repo
    }

    fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(&self.root)
            .env("GIT_CONFIG_PARAMETERS", "")
            .env("GIT_TERMINAL_PROMPT", "0")
            .output_locked()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn write(&self, rel: &str, size: usize) {
        let path = self.root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![b'x'; size]).unwrap();
    }

    fn commit_all(&self, message: &str) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", message]);
    }
}

fn unique_tag() -> String {
    format!("t{}", UNIQUE.fetch_add(1, Ordering::SeqCst))
}

/// A realistic mixed repository: committed source, build output partially
/// ignored, caches, a big binary, unicode names. Asserts classification,
/// hygiene flags, large-file discovery, and honest non-truncated totals.
#[test]
fn mixed_repo_reports_artifacts_gaps_and_large_files() {
    let repo = TempRepo::new();
    let tag = unique_tag();

    // Committed source.
    repo.write("src/main.rs", 2_048);
    // Build outputs: node_modules ignored, target NOT ignored (a real gap).
    repo.write("node_modules/left-pad/index.js", 40_000);
    repo.write("target/debug/thing.rlib", 90_000);
    repo.write("__pycache__/mod.cpython-312.pyc", 12_000);
    fs::write(
        repo.root.join(".gitignore"),
        "node_modules/\n__pycache__/\n",
    )
    .unwrap();
    repo.commit_all("initial");

    // A large binary above the threshold, outside any artifact dir.
    repo.write(&format!("assets/movie-{tag}.bin"), 11 * 1024 * 1024);

    let report = scan_storage(repo.root.to_str().unwrap()).expect("scan ok");

    // Totals are floors that cover every walked byte exactly once.
    assert!(!report.scan.truncated);
    assert_eq!(
        report.totals.grand_bytes,
        report.totals.worktree_bytes + report.totals.git_dir_bytes
    );
    assert!(report.totals.grand_bytes >= 11 * 1024 * 1024);
    assert!(report.totals.build_artifacts_bytes >= 130_000);
    assert!(report.totals.cache_artifacts_bytes >= 12_000);

    // Artifact classification + hygiene cross-checks.
    let by_path = |p: &str| {
        report
            .artifacts
            .iter()
            .find(|a| a.path == p)
            .unwrap_or_else(|| {
                panic!(
                    "artifact {p} missing from {:?}",
                    report
                        .artifacts
                        .iter()
                        .map(|a| a.path.clone())
                        .collect::<Vec<_>>()
                )
            })
    };
    let node_modules = by_path("node_modules");
    assert_eq!(node_modules.bytes, 40_000);
    assert!(!node_modules.unignored, "node_modules IS ignored");
    let target = by_path("target");
    assert!(target.unignored, "target has no ignore rule: reported gap");
    assert_eq!(by_path("__pycache__").bytes, 12_000);

    // Large-file discovery reports the relative path, biggest first.
    assert_eq!(report.largest_files.len(), 1);
    assert!(
        report.largest_files[0]
            .path
            .contains(&format!("movie-{tag}.bin")),
        "unexpected large file: {:?}",
        report.largest_files[0].path
    );
    assert_eq!(report.largest_files[0].bytes, 11 * 1024 * 1024);

    // Git internals: at least one pack after commit; index accounted.
    assert!(report.git.total_bytes > 0);
    assert!(report.git.index_bytes > 0 || report.is_bare);
}

/// An ignored directory that still has files in the INDEX is the classic
/// history-bloat trap; the scanner must surface it via tracked_files.
#[test]
fn committed_cache_inside_ignored_dir_is_flagged_as_tracked() {
    let repo = TempRepo::new();
    repo.write("coverage/lcov.info", 30_000);
    repo.commit_all("accidentally committed coverage");
    fs::write(repo.root.join(".gitignore"), "coverage/\n").unwrap();

    let report = scan_storage(repo.root.to_str().unwrap()).unwrap();
    let coverage = report
        .artifacts
        .iter()
        .find(|a| a.path == "coverage")
        .expect("coverage dir classified");
    assert!(!coverage.unignored, "covered by .gitignore now");
    assert_eq!(coverage.tracked_files, 1, "but still in the index");
}

/// A self-referential symlink (`ln -s .`) must neither hang nor inflate:
/// links are never followed, so their own size counts once.
#[test]
fn symlink_loop_does_not_hang_or_explode() {
    let repo = TempRepo::new();
    repo.write("src/app.ts", 500);
    #[cfg(unix)]
    std::os::unix::fs::symlink(".", repo.root.join("loop")).unwrap();

    let started = std::time::Instant::now();
    let report = scan_storage(repo.root.to_str().unwrap());
    let elapsed = started.elapsed();
    let report = report.expect("scan survives a symlink loop");
    assert!(
        !report.scan.truncated,
        "loop link is skipped, not descended"
    );
    assert!(
        elapsed < common::env::coverage_relaxed(Duration::from_secs(10)),
        "no pathological walk"
    );
    // Exactly one 'loop' entry worth of link-size, not exponential growth.
    let expected_floor = 500u64;
    assert!(
        report.totals.worktree_bytes < expected_floor * 100,
        "symlink loop inflated the total: {}",
        report.totals.worktree_bytes
    );
}

/// A directory with no read permission is skipped and counted, never fatal,
/// and never reported as truncation by itself.
#[cfg(unix)]
#[test]
fn permission_denied_subtree_degrades_gracefully() {
    use std::os::unix::fs::PermissionsExt;
    let repo = TempRepo::new();
    repo.write("open/file.txt", 1_000);
    repo.write("locked/secret.txt", 2_000);
    let locked = repo.root.join("locked");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();

    let result = scan_storage(repo.root.to_str().unwrap());
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    let report = result.expect("unreadable subtree must not fail the scan");
    assert!(report.scan.permission_denied >= 1);
    assert!(report.totals.worktree_bytes >= 1_000);
}

/// Fanout and depth attacks must end in `truncated: true`, with partial
/// (nonzero) totals rather than a lie of completeness.
#[test]
fn budget_attacks_report_truncation_honestly() {
    let repo = TempRepo::new();
    let fan = repo.root.join("fan");
    fs::create_dir_all(&fan).unwrap();
    // One directory with more entries than the per-directory cap.
    for i in 0..4_100 {
        fs::write(fan.join(format!("f{i:05}")), b"z").unwrap();
    }

    let report = scan_storage(repo.root.to_str().unwrap()).unwrap();
    assert!(report.scan.truncated, "fanout beyond cap must be flagged");
    assert!(report.totals.worktree_bytes > 0);
}

mod bare_and_worktrees {
    use super::*;
    use waylode_lib::procguard::LockedSpawn;

    /// A bare repository scans cleanly: no worktree sections, git internals
    /// still fully present.
    #[test]
    fn bare_repo_scans_without_worktree_sections() {
        let guard = tempfile::tempdir().unwrap();
        let seed = TempRepo::new();
        seed.write("src/lib.rs", 3_000);
        seed.commit_all("seed");
        let bare = guard.path().join("bare.git");
        let out = Command::new("git")
            .args([
                "clone",
                "--quiet",
                "--bare",
                seed.root.to_str().unwrap(),
                bare.to_str().unwrap(),
            ])
            .env("GIT_CONFIG_PARAMETERS", "")
            .output_locked()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );

        common::trust_repo(&bare);
        let report = scan_storage(bare.to_str().unwrap()).unwrap();
        assert!(report.is_bare);
        assert_eq!(report.totals.worktree_bytes, 0);
        assert!(report.git.total_bytes > 0);
        assert!(report.artifacts.is_empty());
    }

    /// Linked worktrees are sized individually and the main worktree never
    /// appears in the per-worktree list.
    #[test]
    fn linked_worktrees_are_sized_and_main_is_excluded() {
        let repo = TempRepo::new();
        repo.write("src/base.rs", 6_000);
        repo.commit_all("base");

        let guard = tempfile::tempdir().unwrap();
        let wt_path = guard.path().join("feature-wt");
        repo.git(&[
            "worktree",
            "add",
            "-b",
            "feature/heavy",
            wt_path.to_str().unwrap(),
        ]);
        fs::create_dir_all(wt_path.join("node_modules/pkg")).unwrap();
        fs::write(wt_path.join("node_modules/pkg/i.js"), vec![b'y'; 70_000]).unwrap();

        let report = scan_storage(repo.root.to_str().unwrap()).unwrap();
        assert_eq!(report.worktrees.len(), 1, "main worktree excluded");
        let wt = &report.worktrees[0];
        assert_eq!(wt.branch.as_deref(), Some("feature/heavy"));
        assert!(wt.bytes >= 70_000, "worktree subtree sized");
    }

    /// Stale-branch weight: a branch merged into main counts as deletable;
    /// a branch whose upstream vanished is flagged gone-upstream.
    #[test]
    fn branch_summary_counts_merged_and_gone_upstreams() {
        let repo = TempRepo::new();
        repo.write("a.txt", 10);
        repo.commit_all("base");
        repo.git(&["branch", "done/deleted-later"]);
        repo.git(&["checkout", "-q", "-b", "orphan/upstream-gone"]);
        repo.write("b.txt", 20);
        repo.commit_all("on orphan");
        repo.git(&["remote", "add", "origin", "./nowhere.git"]);
        repo.git(&[
            "update-ref",
            "refs/remotes/origin/orphan/upstream-gone",
            "HEAD",
        ]);
        repo.git(&["branch", "--set-upstream-to=origin/orphan/upstream-gone"]);
        // The upstream then vanishes from the remote: only now is it "gone".
        repo.git(&[
            "update-ref",
            "-d",
            "refs/remotes/origin/orphan/upstream-gone",
        ]);
        repo.git(&["checkout", "-q", "main"]);
        // Merge the orphan branch so ONLY done/deleted-later is merged-stale.
        repo.git(&["merge", "--quiet", "--ff-only", "orphan/upstream-gone"]);

        let report = scan_storage(repo.root.to_str().unwrap()).unwrap();
        assert!(report.branches.local_count >= 3);
        let names = &report.branches.sample_merged_stale;
        assert!(
            names.iter().any(|n| n == "done/deleted-later"),
            "merged branch should be a cleanup candidate: {names:?}"
        );
        // The orphan branch was ff-merged, so it sits at main's own tip with
        // nothing ahead: that is not "merged" (it reads the same as a fresh
        // branch), and a gone upstream is not evidence of a merge either. It
        // is counted as a gone upstream, not as a cleanup candidate.
        assert!(
            !names.iter().any(|n| n == "orphan/upstream-gone"),
            "a same-tip branch with a gone upstream is not a cleanup candidate: {names:?}"
        );
        assert!(
            report
                .branches
                .sample_gone_upstream
                .iter()
                .any(|n| n == "orphan/upstream-gone"),
            "its upstream is still reported gone: {:?}",
            report.branches.sample_gone_upstream
        );
        assert!(
            !report
                .branches
                .sample_merged_stale
                .iter()
                .any(|n| n == "main"),
            "default branch is always protected: {names:?}"
        );
    }
}

/// Concurrent scans over the same repository must all succeed with identical
/// headline numbers — the blocking-pool seam and read-only walks race-free.
#[test]
fn concurrent_scans_are_deterministic() {
    let repo = TempRepo::new();
    repo.write("node_modules/x/index.js", 25_000);
    repo.write("src/main.rs", 5_000);
    repo.commit_all("concurrent");

    let root = repo.root.clone();
    let mut handles = Vec::new();
    for _ in 0..4 {
        let root = root.clone();
        handles.push(std::thread::spawn(move || {
            scan_storage(root.to_str().unwrap()).expect("concurrent scan")
        }));
    }
    let mut totals = Vec::new();
    for handle in handles {
        let report = handle.join().expect("no panic under concurrency");
        assert!(!report.scan.truncated);
        assert!(report.totals.build_artifacts_bytes >= 25_000);
        totals.push(report.totals.grand_bytes);
    }
    totals.dedup();
    assert_eq!(
        totals.len(),
        1,
        "identical trees must scan identically: {totals:?}"
    );
}

/// Unicode and space-laden paths survive the whole pipeline: walking,
/// relative-path reporting, ignore checks, and tracked counting.
#[test]
fn unicode_paths_survive_end_to_end() {
    let repo = TempRepo::new();
    let weird = "docs/日本語 ño/файл.md";
    repo.write(weird, 300);
    repo.write("dist/ünïcode.js", 9_000);
    repo.commit_all("unicode");

    let report = scan_storage(repo.root.to_str().unwrap()).unwrap();
    assert!(!report.scan.truncated);
    let dist = report
        .artifacts
        .iter()
        .find(|a| a.path == "dist")
        .expect("dist classified despite sibling unicode dirs");
    assert_eq!(dist.bytes, 9_000);
    // Committed unicode file is tracked somewhere in the tree (ls-files).
    assert!(report.git.index_bytes > 0, "index present");
}

/// A missing/unreadable repository fails loudly and quickly — the boundary
/// between "invalid input" and "degraded report" must stay sharp.
#[test]
fn invalid_repositories_fail_loudly() {
    let guard = tempfile::tempdir().unwrap();
    let plain = guard.path().join("plain");
    fs::create_dir_all(&plain).unwrap();
    assert!(scan_storage(plain.to_str().unwrap()).is_err());
    assert!(scan_storage(guard.path().join("missing").to_str().unwrap()).is_err());
}

/// Hard links inside build directories (e.g. Cargo's target/debug/libfoo.a
/// hard-linked to target/debug/deps/libfoo-hash.a) must not be double-counted.
#[cfg(unix)]
#[test]
fn hardlinks_are_deduplicated_on_unix() {
    let repo = TempRepo::new();
    repo.write("src/main.rs", 100);
    repo.commit_all("init");

    let dep_path = repo.root.join("target/debug/deps/libfoo.a");
    let top_path = repo.root.join("target/debug/libfoo.a");
    fs::create_dir_all(dep_path.parent().unwrap()).unwrap();
    fs::write(&dep_path, vec![b'x'; 200_000]).unwrap();
    fs::hard_link(&dep_path, &top_path).expect("create hardlink");

    let report = scan_storage(repo.root.to_str().unwrap()).unwrap();
    assert!(!report.scan.truncated);
    // The target artifact should count the 200 KB physical file once, not twice.
    let target = report
        .artifacts
        .iter()
        .find(|a| a.path == "target")
        .expect("target found");
    assert_eq!(
        target.bytes, 200_000,
        "hard links must be deduplicated in artifact totals"
    );
}

/// Large fanout (> 4,000 files) inside a known artifact directory (like Cargo's
/// target/debug/deps) must NOT trigger premature truncation.
#[test]
fn large_fanout_inside_artifact_does_not_truncate() {
    let repo = TempRepo::new();
    repo.write("src/lib.rs", 50);
    repo.commit_all("init");

    let deps = repo.root.join("target/debug/deps");
    fs::create_dir_all(&deps).unwrap();
    for i in 0..4_200 {
        fs::write(deps.join(format!("lib{i:05}.rlib")), b"r").unwrap();
    }

    let report = scan_storage(repo.root.to_str().unwrap()).unwrap();
    assert!(
        !report.scan.truncated,
        "large fanout in artifact dir must not truncate"
    );
    let target = report
        .artifacts
        .iter()
        .find(|a| a.path == "target")
        .expect("target found");
    assert_eq!(target.bytes, 4_200);
}

/// Known build containers (like target) must roll up nested build/ and out/
/// directories rather than fragmenting into separate artifact rows.
#[test]
fn nested_build_and_out_dirs_inside_target_roll_up() {
    let repo = TempRepo::new();
    repo.write("src/lib.rs", 50);
    repo.commit_all("init");

    repo.write("target/debug/app", 10_000);
    repo.write("target/debug/build/pkg-hash/out/libsqlite3.a", 25_000);

    let report = scan_storage(repo.root.to_str().unwrap()).unwrap();
    assert!(!report.scan.truncated);

    // Target must appear as a single row containing all 35,000 bytes.
    let target = report
        .artifacts
        .iter()
        .find(|a| a.path == "target")
        .expect("target found");
    assert_eq!(
        target.bytes, 35_000,
        "nested build/out bytes must roll up to target"
    );

    // There should be NO child artifact rows for target/debug/build or out.
    assert!(
        !report
            .artifacts
            .iter()
            .any(|a| a.path.contains("target/debug/build")),
        "inner build folder must not fragment into a separate artifact row"
    );
}

/// Source directories like src/lib/coverage must not be misclassified as cache artifacts.
#[test]
fn source_subdirectories_are_not_classified_as_artifacts() {
    let repo = TempRepo::new();
    repo.write("src/lib/coverage/index.ts", 1_000);
    repo.write("src/lib/coverage/calc.ts", 2_000);
    repo.write("vendor/parser.c", 5_000);
    repo.commit_all("tracked source code");

    let report = scan_storage(repo.root.to_str().unwrap()).unwrap();
    assert!(!report.scan.truncated);

    assert!(
        !report
            .artifacts
            .iter()
            .any(|a| a.path == "src/lib/coverage"),
        "src/lib/coverage must not be treated as a cache artifact"
    );
    assert!(
        !report.artifacts.iter().any(|a| a.path == "vendor"),
        "tracked vendor source directory must not be treated as an unignored build artifact"
    );
}

/// Developer tool / agent caches (.devcouncil, .gitnexus, .cursor, .claude)
/// must be classified as cache artifacts.
#[test]
fn agent_and_tool_caches_are_classified() {
    let repo = TempRepo::new();
    repo.write("src/main.rs", 100);
    repo.write(".devcouncil/index.sqlite", 60_000);
    repo.write(".gitnexus/cache.bin", 40_000);
    repo.commit_all("init");

    let report = scan_storage(repo.root.to_str().unwrap()).unwrap();
    assert!(!report.scan.truncated);

    let devcouncil = report
        .artifacts
        .iter()
        .find(|a| a.path == ".devcouncil")
        .expect(".devcouncil must be recognized as an artifact");
    assert_eq!(devcouncil.kind, waylode_lib::storage::ArtifactKind::Cache);
    assert_eq!(devcouncil.bytes, 60_000);

    let gitnexus = report
        .artifacts
        .iter()
        .find(|a| a.path == ".gitnexus")
        .expect(".gitnexus must be recognized as an artifact");
    assert_eq!(gitnexus.kind, waylode_lib::storage::ArtifactKind::Cache);
    assert_eq!(gitnexus.bytes, 40_000);

    assert!(report.totals.cache_artifacts_bytes >= 100_000);
}

/// Linked worktrees created inside the repo (e.g. .claude/worktrees/*) must NOT
/// leak into the main working tree totals, artifacts, or largest files.
#[test]
fn worktrees_inside_repo_are_excluded_from_main_and_sized_individually() {
    let repo = TempRepo::new();
    repo.write("src/main.rs", 5_000);
    repo.commit_all("base");

    let wt_path = repo.root.join(".claude/worktrees/feat-nested");
    fs::create_dir_all(wt_path.parent().unwrap()).unwrap();
    repo.git(&[
        "worktree",
        "add",
        "-b",
        "feature/claude-nested",
        wt_path.to_str().unwrap(),
    ]);

    fs::create_dir_all(wt_path.join("node_modules/pkg")).unwrap();
    fs::write(
        wt_path.join("node_modules/pkg/index.js"),
        vec![b'y'; 80_000],
    )
    .unwrap();
    fs::create_dir_all(wt_path.join(".gocache")).unwrap();
    fs::write(wt_path.join(".gocache/build.bin"), vec![b'z'; 60_000]).unwrap();

    let report = scan_storage(repo.root.to_str().unwrap()).unwrap();

    // 1. Exactly 1 linked worktree discovered and sized.
    assert_eq!(report.worktrees.len(), 1);
    let wt = &report.worktrees[0];
    assert_eq!(wt.branch.as_deref(), Some("feature/claude-nested"));
    assert!(
        wt.bytes >= 140_000,
        "linked worktree should be sized: {}",
        wt.bytes
    );

    // 2. Main worktree bytes must NOT contain the 140 KB from the nested worktree.
    assert!(
        report.totals.worktree_bytes < 50_000,
        "main worktree bytes swallowed nested worktree: {}",
        report.totals.worktree_bytes
    );

    // 3. Artifacts table for main repo must NOT contain child artifacts from inside the worktree.
    assert!(
        !report
            .artifacts
            .iter()
            .any(|a| a.path.contains(".claude/worktrees/feat-nested")),
        "nested worktree artifacts leaked into main artifacts table: {:?}",
        report.artifacts
    );
}

/// Go, temporary, and log ecosystem caches must be categorized as ArtifactKind::Cache.
#[test]
fn go_and_temp_and_log_caches_are_classified() {
    let repo = TempRepo::new();
    repo.write("src/main.go", 200);
    repo.write(".gocache/build.o", 25_000);
    repo.write(".gopath/pkg.a", 30_000);
    repo.write(".gomodcache/mod.zip", 15_000);
    repo.write("tmp/scratch.dat", 10_000);
    repo.write("logs/test.log", 12_000);
    repo.write(".bench-cache/run.json", 8_000);
    repo.write(".opencode/state.db", 6_000);
    repo.commit_all("go and tool setup");

    let report = scan_storage(repo.root.to_str().unwrap()).unwrap();
    assert!(!report.scan.truncated);

    let paths: Vec<String> = report.artifacts.iter().map(|a| a.path.clone()).collect();
    assert!(
        paths.contains(&".gocache".to_string()),
        "missing .gocache: {paths:?}"
    );
    assert!(
        paths.contains(&".gopath".to_string()),
        "missing .gopath: {paths:?}"
    );
    assert!(
        paths.contains(&".gomodcache".to_string()),
        "missing .gomodcache: {paths:?}"
    );
    assert!(paths.contains(&"tmp".to_string()), "missing tmp: {paths:?}");
    assert!(
        paths.contains(&"logs".to_string()),
        "missing logs: {paths:?}"
    );
    assert!(
        paths.contains(&".bench-cache".to_string()),
        "missing .bench-cache: {paths:?}"
    );
    assert!(
        paths.contains(&".opencode".to_string()),
        "missing .opencode: {paths:?}"
    );

    for a in &report.artifacts {
        assert_eq!(a.kind, waylode_lib::storage::ArtifactKind::Cache);
    }
    assert!(report.totals.cache_artifacts_bytes >= 106_000);
}

/// Git data totals must never report 0 B when git objects exist.
#[test]
fn git_totals_never_report_zero_when_objects_exist() {
    let repo = TempRepo::new();
    repo.write("seed.txt", 10_000);
    repo.commit_all("initial");
    // Force packfile creation
    repo.git(&["gc", "--quiet"]);

    let report = scan_storage(repo.root.to_str().unwrap()).unwrap();
    assert!(report.git.pack_bytes > 0, "packfile should exist");
    assert!(
        report.totals.git_dir_bytes >= report.git.pack_bytes,
        "git_dir_bytes ({}) must be at least pack_bytes ({})",
        report.totals.git_dir_bytes,
        report.git.pack_bytes
    );
    assert!(report.git.total_bytes >= report.git.pack_bytes);
}

/// Runaway recursive project nesting (e.g. X/.../X/.../X) is pruned without hanging.
#[test]
fn runaway_recursive_project_nesting_is_pruned() {
    let repo = TempRepo::new();
    repo.write("src/lib.rs", 1_000);
    let runaway = repo
        .root
        .join("backend/go_orchestrator/backend/go_orchestrator/backend/go_orchestrator");
    fs::create_dir_all(&runaway).unwrap();
    fs::write(runaway.join("stray.bin"), vec![b'x'; 20_000]).unwrap();
    repo.commit_all("base");

    let report = scan_storage(repo.root.to_str().unwrap()).unwrap();
    // Scan completes promptly and marks truncation
    assert!(
        report.scan.truncated,
        "runaway directory cycle must trigger truncation"
    );
    assert!(report.totals.worktree_bytes >= 1_000);
}

// ─── Reclaim audit ────────────────────────────────────────────────────────
//
// The audit's whole value is that its bottom line can be trusted, so these
// pin the accounting rules rather than any particular byte figure.

fn ignore(repo: &TempRepo, body: &str) {
    fs::write(repo.root.join(".gitignore"), body).unwrap();
}

/// Whether a build directory's size is exact on this platform. On Linux
/// GitPulse makes reflink clones (`FICLONE`) and nothing reads how much of a
/// tree they share, so its logical length is only an upper bound: the audit
/// labels it `Estimated` and keeps it out of the headline
/// (`ReclaimSizing::MayShare`). Elsewhere a fully walked tree is `Measured`.
const SIZES_ARE_EXACT: bool = !cfg!(target_os = "linux");

/// A build directory with nothing committed in it is safe, and counted toward
/// the headline where its size is exact; where it is only an upper bound
/// (Linux) it is counted as estimated instead, never as reclaimable.
#[test]
fn reclaim_counts_a_clean_build_directory_as_recoverable() {
    let repo = TempRepo::new();
    ignore(&repo, "target/\n");
    repo.write("target/debug/blob.bin", 200_000);
    repo.write("src/main.rs", 64);
    repo.commit_all("seed");

    let report = scan_storage(repo.root.to_str().unwrap()).expect("scan ok");
    let item = report
        .reclaim
        .iter()
        .find(|i| i.label.starts_with("target"))
        .expect("the build directory must appear in the audit");
    assert_eq!(item.safety, ReclaimSafety::Safe);
    assert!(item.bytes >= 200_000, "bytes = {}", item.bytes);
    assert!(item.blocked_reason.is_none());
    if SIZES_ARE_EXACT {
        assert_eq!(item.confidence, ReclaimConfidence::Measured);
        assert!(
            report.reclaim_summary.reclaimable_bytes >= 200_000,
            "a measured, safe item must reach the headline: {:?}",
            report.reclaim_summary
        );
    } else {
        assert_eq!(item.confidence, ReclaimConfidence::Estimated);
        assert!(
            item.detail.contains("upper bound"),
            "an estimate must say it is an upper bound: {}",
            item.detail
        );
        assert_eq!(
            report.reclaim_summary.reclaimable_bytes, 0,
            "an upper bound is never promised as free space: {:?}",
            report.reclaim_summary
        );
        assert!(
            report.reclaim_summary.estimated_bytes >= 200_000,
            "a safe item sized as an upper bound is counted as estimated: {:?}",
            report.reclaim_summary
        );
    }
}

/// THE ACCOUNTING RULE: the headline counts measured *and* safe bytes only.
///
/// Committed build output is not safe — deleting it is a commit. Folding it
/// into "reclaimable" would promise space the user can only have by losing
/// tracked content. Where its size is exact it is counted as needing review;
/// where it is an upper bound (Linux) it is counted as estimated.
#[test]
fn committed_build_output_is_not_counted_as_reclaimable() {
    let repo = TempRepo::new();
    repo.write("dist/bundle.js", 150_000);
    repo.commit_all("commit the build output");

    let report = scan_storage(repo.root.to_str().unwrap()).expect("scan ok");
    let item = report
        .reclaim
        .iter()
        .find(|i| i.label.starts_with("dist"))
        .expect("a committed build directory is still audited");
    assert_eq!(item.safety, ReclaimSafety::NeedsReview);
    assert!(
        item.blocked_reason.is_some(),
        "a blocked item must say what blocks it"
    );
    assert_eq!(
        report.reclaim_summary.reclaimable_bytes, 0,
        "tracked content must never be promised as free space"
    );
    let counted = if SIZES_ARE_EXACT {
        report.reclaim_summary.needs_review_bytes
    } else {
        report.reclaim_summary.estimated_bytes
    };
    assert!(
        counted >= 150_000,
        "committed build output must still be counted somewhere: {:?}",
        report.reclaim_summary
    );
}

/// Every item lands in exactly one bucket of the summary.
#[test]
fn the_summary_partitions_every_item_exactly_once() {
    let repo = TempRepo::new();
    ignore(&repo, "target/\nnode_modules/\n");
    repo.write("target/a.bin", 120_000);
    repo.write("node_modules/pkg/b.bin", 90_000);
    repo.write("src/main.rs", 64);
    repo.commit_all("seed");

    let report = scan_storage(repo.root.to_str().unwrap()).expect("scan ok");
    let summary = &report.reclaim_summary;
    assert_eq!(summary.item_count, report.reclaim.len());

    let mut measured_safe = 0u64;
    let mut estimated = 0u64;
    let mut review = 0u64;
    for item in &report.reclaim {
        match (item.confidence, item.safety) {
            (ReclaimConfidence::Measured, ReclaimSafety::Safe) => measured_safe += item.bytes,
            (ReclaimConfidence::Estimated, _) => estimated += item.bytes,
            (ReclaimConfidence::Measured, ReclaimSafety::NeedsReview) => review += item.bytes,
        }
    }
    assert_eq!(summary.reclaimable_bytes, measured_safe);
    assert_eq!(summary.estimated_bytes, estimated);
    assert_eq!(summary.needs_review_bytes, review);
}

/// Every row must carry an action; a row the user cannot act on is noise.
#[test]
fn every_reclaim_item_states_an_action_and_a_reason() {
    let repo = TempRepo::new();
    ignore(&repo, "target/\n");
    repo.write("target/big.bin", 300_000);
    repo.write("data/huge.bin", 11 * 1024 * 1024);
    repo.commit_all("seed");

    let report = scan_storage(repo.root.to_str().unwrap()).expect("scan ok");
    assert!(!report.reclaim.is_empty());
    for item in &report.reclaim {
        assert!(
            !item.action.trim().is_empty(),
            "{:?} has no action",
            item.label
        );
        assert!(
            !item.detail.trim().is_empty(),
            "{:?} has no reason",
            item.label
        );
        assert!(!item.label.trim().is_empty());
    }
}

/// Rows are largest-first with a stable tiebreak, so two scans of an unchanged
/// repository produce byte-identical reports.
#[test]
fn reclaim_ordering_is_deterministic_and_largest_first() {
    let repo = TempRepo::new();
    ignore(&repo, "target/\nnode_modules/\n.cache/\n");
    repo.write("target/a.bin", 300_000);
    repo.write("node_modules/b.bin", 200_000);
    repo.write(".cache/c.bin", 100_000);
    repo.write("src/main.rs", 64);
    repo.commit_all("seed");

    let path = repo.root.to_str().unwrap();
    let first = scan_storage(path).expect("scan ok");
    let second = scan_storage(path).expect("rescan ok");

    let labels: Vec<&str> = first.reclaim.iter().map(|i| i.label.as_str()).collect();
    let again: Vec<&str> = second.reclaim.iter().map(|i| i.label.as_str()).collect();
    assert_eq!(
        labels, again,
        "an unchanged repository must audit identically"
    );

    for pair in first.reclaim.windows(2) {
        assert!(
            pair[0].bytes >= pair[1].bytes,
            "{} ({}) sorted before {} ({})",
            pair[0].label,
            pair[0].bytes,
            pair[1].label,
            pair[1].bytes
        );
    }
}

/// The audit's partial flag must track the scan's: a truncated walk produces a
/// sample, and its total is a floor.
#[test]
fn the_audit_partial_flag_tracks_the_scan() {
    let repo = TempRepo::new();
    repo.write("src/main.rs", 64);
    repo.commit_all("seed");
    let report = scan_storage(repo.root.to_str().unwrap()).expect("scan ok");
    assert_eq!(report.reclaim_summary.partial, report.scan.truncated);
}

/// A repository with nothing to clean must produce an empty audit rather than
/// invented busywork.
#[test]
fn a_clean_repository_has_an_empty_audit() {
    let repo = TempRepo::new();
    repo.write("src/main.rs", 64);
    repo.write("README.md", 32);
    repo.commit_all("seed");

    let report = scan_storage(repo.root.to_str().unwrap()).expect("scan ok");
    assert!(
        report.reclaim.is_empty(),
        "nothing to reclaim, but got {:?}",
        report.reclaim.iter().map(|i| &i.label).collect::<Vec<_>>()
    );
    assert_eq!(report.reclaim_summary.reclaimable_bytes, 0);
    assert_eq!(report.reclaim_summary.item_count, 0);
}

/// THE NEW DETECTION: a worktree deleted with `rm -rf` leaves admin state in
/// `.git/worktrees` that nothing in the previous report noticed —
/// `worktrees_admin_bytes` counted the space and attributed it to a live
/// worktree.
#[test]
fn an_orphaned_worktree_admin_directory_is_found_and_prunable() {
    let repo = TempRepo::new();
    repo.write("src/main.rs", 64);
    repo.commit_all("seed");

    let linked = repo.root.parent().unwrap().join("gone-worktree");
    repo.git(&[
        "worktree",
        "add",
        "-q",
        linked.to_str().unwrap(),
        "-b",
        "side",
    ]);
    // Delete the checkout the way a user in a hurry does, leaving the admin
    // directory behind.
    fs::remove_dir_all(&linked).unwrap();

    let report = scan_storage(repo.root.to_str().unwrap()).expect("scan ok");
    let item = report
        .reclaim
        .iter()
        .find(|i| i.label.starts_with(".git/worktrees/"))
        .unwrap_or_else(|| {
            panic!(
                "orphaned worktree admin not audited; rows: {:?}",
                report.reclaim.iter().map(|i| &i.label).collect::<Vec<_>>()
            )
        });
    assert_eq!(item.safety, ReclaimSafety::Safe);
    assert_eq!(item.confidence, ReclaimConfidence::Measured);
    assert_eq!(item.action, "git worktree prune");
}
