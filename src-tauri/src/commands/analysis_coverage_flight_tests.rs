use super::*;
use crate::analyzer::coverage::CoverageScanSnapshot;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

fn empty_snapshot(enriched: bool) -> Result<Arc<CoverageScanSnapshot>, CommandError> {
    Ok(Arc::new(CoverageScanSnapshot {
        report: CoverageReport {
            families: Vec::new(),
            languages: Vec::new(),
            artifacts: Vec::new(),
            files: Vec::new(),
            overall: Default::default(),
            truncated: false,
            limit_notices: Vec::new(),
            go_modules: Vec::new(),
            go_modules_partial: false,
        },
        hit_maps: Arc::new(HashMap::new()),
        enriched,
    }))
}

#[test]
fn concurrent_coverage_and_file_lookups_for_one_repo_share_one_scan() {
    let dir = tempfile::TempDir::new().unwrap();
    let repo_str = dir.path().to_string_lossy().into_owned();
    let aliased_str = format!("{repo_str}/.");
    let canonical_key = canonical_coverage_key(&repo_str);

    let flights = Arc::new(CoverageFlights::default());
    let runs = Arc::new(AtomicUsize::new(0));
    let leader = {
        let (flights, runs, repo_str, canonical_key) = (
            Arc::clone(&flights),
            Arc::clone(&runs),
            repo_str.clone(),
            canonical_key.clone(),
        );
        std::thread::spawn(move || {
            scan_coverage_once(&flights, &repo_str, || {
                runs.fetch_add(1, Ordering::SeqCst);
                crate::test_support::wait_until(Duration::from_secs(30), || {
                    flights.followers(&canonical_key) > 0 || runs.load(Ordering::SeqCst) > 1
                });
                empty_snapshot(true)
            })
        })
    };
    assert!(
        crate::test_support::wait_until(Duration::from_secs(30), || {
            runs.load(Ordering::SeqCst) > 0
        }),
        "the leader's coverage scan never started"
    );
    // Simulate a concurrent cmd_get_file_coverage arriving via an aliased path
    // to the same canonical repository.
    let follower = scan_coverage_once(&flights, &aliased_str, || {
        runs.fetch_add(1, Ordering::SeqCst);
        empty_snapshot(false)
    });
    let follower_snap = follower.expect("follower should receive leader snapshot");
    let leader_snap = leader.join().unwrap().expect("leader should succeed");
    assert!(Arc::ptr_eq(&leader_snap, &follower_snap));
    assert_eq!(
        runs.load(Ordering::SeqCst),
        1,
        "concurrent scan and file_coverage must coalesce into one scan"
    );
}

#[test]
fn different_repositories_coverage_scans_run_independently() {
    let flights = CoverageFlights::default();
    let runs = AtomicUsize::new(0);
    for repo in ["/coverage-repo-a", "/coverage-repo-b"] {
        let _ = scan_coverage_once(&flights, repo, || {
            runs.fetch_add(1, Ordering::SeqCst);
            empty_snapshot(true)
        });
    }
    assert_eq!(runs.load(Ordering::SeqCst), 2);
}
