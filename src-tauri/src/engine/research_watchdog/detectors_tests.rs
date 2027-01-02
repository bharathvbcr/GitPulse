// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::engine::agent_bus::SeenSession;
use serde_json::json;

const NOW: u64 = 1_800_000_000_000;
const MIN: u64 = 60_000;

/// A Claude Code peer whose record says `record` and whose host says `host`.
fn peer(id: &str, record: &str, host: Option<&'static str>, heard_ms: u64) -> ReconciledPeer {
    ReconciledPeer {
        record: serde_json::from_value(json!({
            "peer_id": id,
            "provider": "claude",
            "surface": "external_cli",
            "provider_session_id": format!("sid-{id}"),
            "worktree_path": "/r",
            "turn_state": record,
            "updated_at_ms": heard_ms,
        }))
        .expect("peer"),
        liveness: "live".into(),
        liveness_reason: None,
        seen: Some(SeenSession {
            turn_state: host,
            ..SeenSession::default()
        }),
    }
}

fn claim(agent_id: &str, updated_at_ms: u64) -> AgentLaneClaim {
    serde_json::from_value(json!({
        "agent_id": agent_id,
        "branch": "main",
        "worktree_path": "/r",
        "sparse_cone": [],
        "claimed_files": ["src/a.rs"],
        "claimed_symbols": [],
        "updated_at_ms": updated_at_ms,
        "expires_at_ms": NOW + 60 * MIN,
    }))
    .expect("claim")
}

fn sweep(
    claims: &[AgentLaneClaim],
    telemetry: &[(&str, LaneWatchdogTelemetry)],
    peers: &[ReconciledPeer],
) -> WatchdogSweepReport {
    bus_sweep(
        claims,
        telemetry
            .iter()
            .map(|(id, known)| ((*id).to_string(), known.clone()))
            .collect(),
        peers,
        NOW,
        &WatchdogConfig::default(),
        &|_| None,
    )
    .expect("sweep")
}

fn said(report: &WatchdogSweepReport, kind: WatchdogFindingKind) -> DetectorReport {
    report
        .detectors
        .iter()
        .find(|detector| detector.detector == kind.as_str())
        .expect("every detector reports")
        .clone()
}

#[test]
fn an_old_file_claim_is_no_heartbeat() {
    let report = sweep(&[claim("a", NOW - 180 * MIN)], &[], &[]);
    assert!(report.findings.is_empty(), "{:?}", report.findings);
    assert_eq!(report.lanes_checked, 1);
    let stale = said(&report, WatchdogFindingKind::StaleHeartbeat);
    assert_eq!(stale.status, DetectorStatus::NoData);
    assert!(
        stale.reason.contains("1 claims without a heartbeat"),
        "{}",
        stale.reason
    );
}

#[test]
fn nothing_recorded_is_no_data_for_every_detector() {
    let report = sweep(&[], &[], &[]);
    assert_eq!(report.detectors.len(), 4);
    for detector in &report.detectors {
        assert_eq!(detector.status, DetectorStatus::NoData, "{detector:?}");
        assert!(!detector.reason.is_empty());
    }
}

#[test]
fn a_recorded_heartbeat_that_stopped_is_stale_and_a_fresh_one_is_ok() {
    let stopped = sweep(
        &[],
        &[("a", LaneWatchdogTelemetry::new(NOW - 2 * MIN))],
        &[],
    );
    assert_eq!(stopped.findings.len(), 1);
    assert_eq!(stopped.findings[0].source, None);
    assert_eq!(
        said(&stopped, WatchdogFindingKind::StaleHeartbeat).status,
        DetectorStatus::Findings
    );
    let fresh = sweep(&[], &[("a", LaneWatchdogTelemetry::new(NOW - 1_000))], &[]);
    assert!(fresh.findings.is_empty());
    assert_eq!(
        said(&fresh, WatchdogFindingKind::StaleHeartbeat).status,
        DetectorStatus::Ok
    );
}

#[test]
fn telemetry_of_an_agent_that_rests_or_left_long_ago_is_never_stale() {
    for (record, host) in [
        ("idle", None),
        ("working", Some("idle")),
        ("working", Some("blocked")),
        ("working", Some("done")),
        ("exited", None),
    ] {
        let report = sweep(
            &[claim("a", NOW)],
            &[("a", LaneWatchdogTelemetry::new(NOW - 30 * MIN))],
            &[peer("a", record, host, NOW - 30 * MIN)],
        );
        assert!(
            report.findings.is_empty(),
            "{record}/{host:?}: {:?}",
            report.findings
        );
    }
    let mut looping = LaneWatchdogTelemetry::new(NOW - RECENT_MS - 1);
    looping.consecutive_retries = 9;
    let report = sweep(&[], &[("gone", looping)], &[]);
    assert!(report.findings.is_empty(), "{:?}", report.findings);
    assert_eq!(report.lanes_checked, 0);
    assert!(said(&report, WatchdogFindingKind::StaleHeartbeat)
        .reason
        .contains("1 not heard of for a day"));
}

#[test]
fn a_working_peer_is_stale_only_past_the_longer_threshold() {
    let at = |age| {
        sweep(
            &[],
            &[],
            &[peer("a", "working", Some("working"), NOW - age)],
        )
    };
    let quiet = at(PEER_STALE_MS - 1);
    assert!(quiet.findings.is_empty());
    assert_eq!(
        said(&quiet, WatchdogFindingKind::StaleHeartbeat).status,
        DetectorStatus::Ok
    );
    let report = at(PEER_STALE_MS);
    assert_eq!(report.findings.len(), 1);
    let finding = &report.findings[0];
    assert_eq!(finding.kind, WatchdogFindingKind::StaleHeartbeat);
    assert_eq!(finding.source.as_deref(), Some(SOURCE_PEER));
    assert_eq!(finding.session_id.as_deref(), Some("sid-a"));
    assert_eq!(finding.severity, WatchdogSeverity::Warning);
    assert_eq!((report.lanes_checked, report.flagged_lanes), (1, 1));
    assert_eq!(report.counts_by_kind["stale_heartbeat"], 1);
    // A long command is still a warning: it cannot be told from a stall.
    assert_eq!(
        at(PEER_STALE_MS * 20).findings[0].severity,
        WatchdogSeverity::Warning
    );
    const { assert!(PEER_STALE_MS >= 10 * MIN) };
}

#[test]
fn a_peer_that_is_not_known_to_work_is_never_stale() {
    let old = NOW - 600 * MIN;
    let mut gone = peer("gone", "working", Some("working"), old);
    gone.liveness = "unknown".into();
    let peers = [
        // Between turns, and waiting for a person, by either word.
        peer("idle", "idle", None, old),
        peer("blocked", "working", Some("blocked"), old),
        peer("idle-now", "working", Some("idle"), old),
        // The host does not say, so it may wait for a permission.
        peer("unsaid", "working", None, old),
        // A registration says `running` of every agent, and nothing moves its time.
        peer("registered", "running", Some("working"), old),
        gone,
    ];
    let report = sweep(&[], &[], &peers);
    assert!(report.findings.is_empty(), "{:?}", report.findings);
    let stale = said(&report, WatchdogFindingKind::StaleHeartbeat);
    assert_eq!(stale.status, DetectorStatus::NoData);
    assert!(
        stale
            .reason
            .contains("1 working, whose host does not say whether they wait for a person"),
        "{}",
        stale.reason
    );
}

#[test]
fn a_ledger_row_after_the_last_hook_is_a_sign_of_life() {
    let peers = [peer("a", "working", Some("working"), NOW - 60 * MIN)];
    let with_row = |row_ms: u64| {
        bus_sweep(
            &[],
            BTreeMap::new(),
            &peers,
            NOW,
            &WatchdogConfig::default(),
            &|session| (session == "sid-a").then_some(row_ms),
        )
        .expect("sweep")
        .findings
        .len()
    };
    assert_eq!(with_row(NOW - MIN), 0);
    assert_eq!(with_row(NOW - 90 * MIN), 1);
}

#[test]
fn an_answer_is_bounded_and_says_what_it_left_out() {
    let telemetry: Vec<(String, LaneWatchdogTelemetry)> = (0..MAX_ANSWER_FINDINGS + 6)
        .map(|n| {
            let mut known = LaneWatchdogTelemetry::new(NOW);
            known.lease_scopes = vec!["src/".into()];
            for file in 0..40 {
                known
                    .touched_files
                    .insert(format!("docs/{file}-{}", "x".repeat(900)));
            }
            (format!("agent-{n:03}"), known)
        })
        .collect();
    let named: Vec<(&str, LaneWatchdogTelemetry)> = telemetry
        .iter()
        .map(|(id, known)| (id.as_str(), known.clone()))
        .collect();
    let mut report = sweep(&[], &named, &[]);
    report.bound_for_answer();
    assert_eq!(report.findings.len(), MAX_ANSWER_FINDINGS);
    assert_eq!(report.findings_left_out, 6);
    assert_eq!(
        report.counts_by_kind["scope_drift"],
        MAX_ANSWER_FINDINGS + 6
    );
    for finding in &report.findings {
        assert_eq!(finding.out_of_scope_paths.len(), MAX_ANSWER_ENTRIES);
        assert_eq!(finding.left_out, 2 * (40 - MAX_ANSWER_ENTRIES));
        assert!(finding.detail.chars().count() <= MAX_ANSWER_CHARS + 1);
        assert!(finding.evidence[0].ends_with('…'));
    }
}
