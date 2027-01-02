// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::handle_watchdog_status;
use crate::ledger::{self, Draft, EventStamp};
use crate::mcp::a2a_tests::trusted_git_repo;
use serde_json::{json, Value};
use std::path::Path;

fn detector<'a>(answer: &'a Value, name: &str) -> &'a Value {
    answer["report"]["detectors"]
        .as_array()
        .expect("detectors")
        .iter()
        .find(|detector| detector["detector"] == name)
        .expect(name)
}

fn record_failure(repo: &str, n: u64) {
    ledger::append(Draft {
        repo_path: repo.into(),
        session_id: Some("7b0c0c52-9f5e-4b0e-8a51-7d1f6f2f0a11".into()),
        action: "session.command".into(),
        object: Some("cargo test".into()),
        detail_json: Some(json!({ "result": "error", "tool_use_id": format!("t{n}") }).to_string()),
        event_stamp: Some(EventStamp {
            occurred_at: ledger::ids::iso8601_utc(ledger::ids::now_millis() - (10 - n) * 1_000),
            occurred_at_basis: "transcript".into(),
            task_basis: "unbound".into(),
        }),
        ..Draft::default()
    })
    .expect("append");
}

/// Every file below the Git folder's own Waylode state, with its bytes.
fn state_files(repo: &str) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    let mut found = Vec::new();
    let mut folders = vec![Path::new(repo).join(".git/gitpulse/lanes")];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                folders.push(path);
            } else {
                found.push((path.clone(), std::fs::read(&path).expect("read")));
            }
        }
    }
    found.sort();
    found
}

#[test]
fn a_repository_nobody_worked_in_has_no_data_and_gets_no_file() {
    let (_dir, repo) = trusted_git_repo();
    let answer = handle_watchdog_status(&repo).expect("status");
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(
        detector(&answer, "retry_loop")["reason"],
        "no retries recorded; only a research build records them; this repository has no ledger"
    );
    assert_eq!(answer["truncated"], false);
    assert_eq!(answer["collision_push_enabled"], false);
    for name in [
        "stale_heartbeat",
        "retry_loop",
        "edit_oscillation",
        "scope_drift",
    ] {
        assert_eq!(detector(&answer, name)["status"], "no_data", "{answer}");
    }
    assert_eq!(answer["report"]["findings"], json!([]));
    assert!(state_files(&repo).is_empty());
}

#[test]
fn a_retry_loop_in_the_ledger_is_found_beside_an_old_claim_and_nothing_is_written() {
    let (_dir, repo) = trusted_git_repo();
    crate::engine::agent_bus::register_or_update_lane(
        &repo,
        "lane-a",
        "main",
        Some(&repo),
        &[],
        &["src/lib.rs".into()],
        &[],
    )
    .expect("claim");
    // Two hours later the claim still holds, and it is no sign of a stall.
    let later = ledger::ids::now_millis() + 2 * 60 * 60_000;
    ledger::ids::with_test_clock(later, || {
        for n in 1..=3 {
            record_failure(&repo, n);
        }
    });
    let before = state_files(&repo);
    let answer =
        ledger::ids::with_test_clock(later, || handle_watchdog_status(&repo)).expect("status");
    assert_eq!(answer["ok"], true, "{answer}");
    let findings = answer["report"]["findings"].as_array().expect("findings");
    assert_eq!(findings.len(), 1, "{answer}");
    assert_eq!(findings[0]["kind"], "retry_loop");
    assert_eq!(findings[0]["source"], "ledger");
    assert_eq!(findings[0]["retry_count"], 3);
    assert_eq!(detector(&answer, "retry_loop")["status"], "findings");
    assert_eq!(detector(&answer, "stale_heartbeat")["status"], "no_data");
    assert_eq!(state_files(&repo), before);
}

#[test]
fn a_damaged_file_is_reported_and_does_not_hide_the_ledger() {
    let (_dir, repo) = trusted_git_repo();
    for n in 1..=3 {
        record_failure(&repo, n);
    }
    let lanes = Path::new(&repo).join(".git/gitpulse/lanes");
    std::fs::create_dir_all(&lanes).expect("lanes");
    for file in ["watchdog.json", "claims.json", "peers.json"] {
        std::fs::write(lanes.join(file), b"{not json").expect("damage");
        let answer = handle_watchdog_status(&repo).expect("status");
        assert_eq!(answer["ok"], false, "{file}: {answer}");
        assert!(!answer["error"].as_str().unwrap_or("").is_empty(), "{file}");
        assert_eq!(
            detector(&answer, "scope_drift")["status"],
            "no_data",
            "{file}"
        );
        assert_eq!(
            detector(&answer, "retry_loop")["status"],
            "findings",
            "{file}: {answer}"
        );
        std::fs::remove_file(lanes.join(file)).expect("remove");
    }
}

#[test]
fn a_repository_nobody_approved_is_refused() {
    use crate::procguard::LockedSpawn;
    let dir = tempfile::tempdir().expect("tempdir");
    let out = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir.path())
        .output_locked()
        .expect("git");
    assert!(out.status.success());
    assert!(handle_watchdog_status(&dir.path().to_string_lossy()).is_err());
}
