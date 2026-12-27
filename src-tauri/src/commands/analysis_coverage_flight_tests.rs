// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::test_support::{git_repo, wait_until, write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(30);

/// Runs a scan that finishes only once a second caller has joined it (or, the
/// defect, started its own), calls `before_finish`, and returns how many scans
/// ran and what the second caller was told.
fn scan_twice_at_once(repo_path: &str, before_finish: impl Fn() + Sync) -> (usize, CoverageScan) {
    let flights = CoverageFlights::default();
    let runs = AtomicUsize::new(0);
    let follower = std::thread::scope(|scope| {
        let leader = scope.spawn(|| {
            scan_coverage_once(&flights, repo_path, || {
                runs.fetch_add(1, Ordering::SeqCst);
                let answer = CoverageScanner::scan_for_watch(repo_path);
                wait_until(WAIT, || {
                    flights.followers(&repo_path.to_string()) > 0 || runs.load(Ordering::SeqCst) > 1
                });
                before_finish();
                answer
            })
        });
        assert!(
            wait_until(WAIT, || runs.load(Ordering::SeqCst) > 0),
            "the first scan never started"
        );
        let follower = scan_coverage_once(&flights, repo_path, || {
            runs.fetch_add(1, Ordering::SeqCst);
            CoverageScanner::scan_for_watch(repo_path)
        });
        assert!(leader.join().unwrap().is_ok());
        follower
    });
    (runs.load(Ordering::SeqCst), follower)
}

/// The defect: every caller ran its own scan of the repository.
#[test]
fn concurrent_coverage_scans_of_one_repository_share_one_run() {
    let repo = git_repo();
    write(repo.path(), "main.go", "package main\n");
    let (runs, answer) = scan_twice_at_once(repo.path().to_str().unwrap(), || {});
    assert!(answer.is_ok());
    assert_eq!(runs, 1);
}

/// A generate step that finishes while an older scan runs must be told about
/// the report it wrote, not that there is none.
#[test]
fn a_scan_that_predates_the_report_does_not_answer_for_it() {
    let repo = git_repo();
    write(repo.path(), "main.go", "package main\n");
    let path = repo.path().to_str().unwrap();
    let (runs, answer) = scan_twice_at_once(path, || {
        write(
            repo.path(),
            "coverage.out",
            "mode: set\nmain.go:1.1,1.10 1 1\n",
        );
    });
    assert_eq!(runs, 2);
    let (report, _) = answer.expect("scan");
    assert_eq!(report.overall.lines_hit, 1, "{report:?}");
}

#[test]
fn coverage_scans_of_different_repositories_run_independently() {
    let flights = CoverageFlights::default();
    let runs = AtomicUsize::new(0);
    for repo in ["/a", "/b"] {
        let answer = scan_coverage_once(&flights, repo, || {
            runs.fetch_add(1, Ordering::SeqCst);
            Err(CommandError::from("scan stub".to_string()))
        });
        assert!(answer.is_err());
    }
    assert_eq!(runs.load(Ordering::SeqCst), 2);
}
