// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Exercises every Pulse-backing reader against a REAL repository.
//!
//! The unit tests build tiny fixture repos, which cannot surface the failures
//! that only appear at real scale: a blame walk over hundreds of files, a
//! `describe --contains` against real tags, a numstat stream past the byte
//! budget. Ignored by default because it needs a repository to point at.
//!
//! GITPULSE_PULSE_REPO=/path/to/repo \
//!   cargo test --manifest-path src-tauri/Cargo.toml \
//!   --test pulse_real_repo_smoke -- --ignored --nocapture

// The hermetic test environment: a per-process home, git config and trust
// store, rewritten before `main`. See `src/test_support/env.rs`.
#[path = "../src/test_support/env.rs"]
mod hermetic_env;

use waylode_lib::engine::GitReader;

fn repo_from_env() -> String {
    // A real repository is read at real scale, not at the production spawn
    // rate this process would otherwise run under (it links the library
    // without `cfg(test)`).
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    std::env::var("GITPULSE_PULSE_REPO").expect("set GITPULSE_PULSE_REPO to a repository path")
}

#[test]
#[ignore = "needs GITPULSE_PULSE_REPO pointing at a real repository"]
fn every_pulse_reader_answers_on_a_real_repository() {
    let path = repo_from_env();

    match GitReader::pulse_report(&path, Some(5_000)) {
        Ok(r) => println!(
            "pulse_report OK commits={} top_files={} exts={} truncated={} payload_truncated={} ms={}",
            r.commits.len(),
            r.top_files_by_churn.len(),
            r.extensions.len(),
            r.truncated,
            r.payload_truncated,
            r.duration_ms
        ),
        Err(e) => panic!("pulse_report FAILED: {e}", e = e.message()),
    }

    match GitReader::knowledge_report(&path, None) {
        Ok(r) => println!(
            "knowledge_report OK scanned={}/{} lines={} bus_factor={} orphans={} truncated={} ms={}",
            r.scanned_files,
            r.candidate_files,
            r.scanned_lines,
            r.bus_factor,
            r.orphaned_files.len(),
            r.truncated,
            r.duration_ms
        ),
        Err(e) => panic!("knowledge_report FAILED: {e}", e = e.message()),
    }

    match GitReader::dora_report(&path, Some(90)) {
        Ok(r) => println!(
            // cfr_n is the rate's denominator: a 0.0% over 0 commits is "not
            // measured", not "clean", so printing the rate alone would repeat
            // in the diagnostic exactly what the UI was fixed to stop doing.
            // scan_of is the window behind that denominator — this diagnostic
            // is where the cap was first visible as "cfr_n=200" against a
            // 532-commit window, so it prints what the sample was cut from
            // rather than leaving the reader to check with rev-list.
            "dora_report OK releases={} freq/wk={:.2} lead_h={:.1} cfr={:.1}% cfr_n={} scan_of={} truncated={} mttr_h={:.1}",
            r.total_releases,
            r.deploy_frequency_per_week,
            r.median_lead_time_hours,
            r.change_failure_rate_pct,
            r.cfr_sample_commits,
            r.commit_scan_window_commits
                .map(|n| n.to_string())
                .unwrap_or_else(|| "n/a".to_string()),
            r.commit_scan_truncated,
            r.mttr_hours
        ),
        Err(e) => panic!("dora_report FAILED: {e}", e = e.message()),
    }
}
