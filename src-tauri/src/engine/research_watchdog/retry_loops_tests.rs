// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::engine::research_watchdog::DetectorStatus;
use serde_json::json;

const NOW: u64 = 1_800_000_000_000;
const MIN: u64 = 60_000;

/// One row of session `s` in the worktree `/r`, `min_ago` before now.
fn row(id: i64, min_ago: u64, action: &str, object: &str, detail: Value) -> LedgerEvent {
    let at = ledger::ids::iso8601_utc(NOW - min_ago * MIN);
    let mut all = json!({ "occurred_at": at, "occurred_at_basis": "transcript" });
    for (key, value) in detail.as_object().expect("object") {
        all[key] = value.clone();
    }
    LedgerEvent {
        id,
        ulid: format!("ulid-{id}"),
        ts_utc: at,
        schema_version: 2,
        repo_path: "/r".into(),
        worktree_path: None,
        actor_kind: "agent".into(),
        actor_id: Some("claude-code".into()),
        session_id: Some("s".into()),
        task_id: None,
        action: action.into(),
        object: Some(object.into()),
        argv_json: None,
        outcome: "ok".into(),
        verdict_json: None,
        before_ref: None,
        after_ref: None,
        duration_ms: None,
        detail_json: Some(all.to_string()),
    }
}

fn failed(id: i64, command: &str) -> LedgerEvent {
    ran(id, command, json!({ "result": "error" }))
}

fn ran(id: i64, command: &str, detail: Value) -> LedgerEvent {
    row(id, 100 - id.unsigned_abs(), COMMAND, command, detail)
}

/// A failure of the last few minutes: with no peer, an older loop is left out.
fn just_failed(id: i64, command: &str) -> LedgerEvent {
    let detail = json!({ "result": "error" });
    row(id, 10 - id.unsigned_abs(), COMMAND, command, detail)
}

/// How often each command still fails at the end of `rows`.
fn still_failing(rows: &[LedgerEvent]) -> Vec<(String, u32)> {
    tail_of(rows, NOW)
        .failing
        .iter()
        .map(|((_, command), failing)| (command.object.clone(), failing.count))
        .collect()
}

fn page(events: Vec<LedgerEvent>) -> EventPage {
    EventPage {
        events,
        byte_capped: false,
        more: false,
        verdict_cuts: BTreeMap::new(),
    }
}

/// A scan over `rows`, which a ledger would return newest first.
fn scan_rows(rows: &[LedgerEvent], peers: &[ReconciledPeer]) -> RetryScan {
    scan_with(NOW, &WatchdogConfig::default(), peers, &|query| {
        let mut events: Vec<LedgerEvent> = rows
            .iter()
            .filter(|row| query.action.as_ref().is_none_or(|a| *a == row.action))
            .filter(|row| query.session_id.is_none() || query.session_id == row.session_id)
            .cloned()
            .collect();
        events.sort_by_key(|row| std::cmp::Reverse(row.id));
        let more = events.len() > query.limit as usize;
        events.truncate(query.limit as usize);
        Ok(Some(EventPage {
            more,
            ..page(events)
        }))
    })
}

fn peer(state: &str, liveness: &str) -> ReconciledPeer {
    ReconciledPeer {
        record: serde_json::from_value(json!({
            "peer_id": "claude:s", "provider": "claude", "surface": "external_cli",
            "provider_session_id": "S", "worktree_path": "/r", "branch": "main",
            "turn_state": state, "updated_at_ms": NOW,
        }))
        .expect("peer"),
        liveness: liveness.into(),
        liveness_reason: None,
        seen: None,
    }
}

#[test]
fn a_command_that_fails_three_times_in_a_row_is_a_loop() {
    let two = [just_failed(1, "cargo test"), just_failed(2, "cargo test")];
    let scan = scan_rows(&two, &[]);
    assert!(scan.findings.is_empty());
    assert_eq!(scan.detector.status, DetectorStatus::Ok);

    let three = [
        just_failed(1, "cargo test"),
        just_failed(2, "cargo test"),
        just_failed(3, "cargo test"),
    ];
    let scan = scan_rows(&three, &[]);
    assert_eq!(scan.detector.status, DetectorStatus::Findings);
    assert!(!scan.cut && scan.error.is_none());
    let [finding] = scan.findings.as_slice() else {
        panic!("{:?}", scan.findings);
    };
    assert_eq!(finding.kind, WatchdogFindingKind::RetryLoop);
    assert_eq!(finding.retry_count, Some(3));
    assert_eq!(finding.subject_id, "session:s");
    assert_eq!(finding.session_id.as_deref(), Some("s"));
    assert_eq!(finding.source.as_deref(), Some(SOURCE_LEDGER));
    assert_eq!(finding.severity, WatchdogSeverity::Warning);
    assert!(finding.evidence.contains(&"command=cargo test".to_string()));
    assert!(finding.evidence.contains(&"event=ulid-3".to_string()));
    // The failed rows can be asked about, and the finding says where.
    assert!(
        finding.detail.ends_with(
            "an event= in evidence is the event_ulid that waylode_failure_analysis takes"
        ),
        "{}",
        finding.detail
    );

    // One loop keeps its fingerprint while it grows.
    let more: Vec<LedgerEvent> = (1..=6).map(|id| just_failed(id, "cargo test")).collect();
    let grown = scan_rows(&more, &[]);
    assert_eq!(grown.findings[0].fingerprint, finding.fingerprint);
    assert_eq!(grown.findings[0].severity, WatchdogSeverity::Critical);
}

#[test]
fn anything_that_moved_the_work_on_ends_a_loop() {
    let between = |step: LedgerEvent| {
        still_failing(&[
            failed(1, "cargo test"),
            failed(2, "cargo test"),
            step,
            failed(4, "cargo test"),
        ])
    };
    let one = vec![("cargo test".to_string(), 1)];
    for (what, step) in [
        ("it passed", ran(3, "cargo test", json!({ "result": "ok" }))),
        (
            "another command passed",
            ran(3, "git pull", json!({ "result": "ok" })),
        ),
        ("its result was not read", ran(3, "cargo test", json!({}))),
        (
            "it went to the background",
            ran(
                3,
                "npm start",
                json!({ "result": "ok", "background": true }),
            ),
        ),
        (
            "an edit",
            row(3, 97, EDIT, "/r/src/a.rs", json!({ "result": "ok" })),
        ),
        (
            "an edit whose result was not read",
            row(3, 97, EDIT, "/r/src/a.rs", json!({})),
        ),
        (
            "a new prompt",
            row(
                3,
                97,
                CONTEXT,
                "u-1",
                json!({ "inputs": { "seen": { "prompt": "k1:aa" }, "missing": [] } }),
            ),
        ),
    ] {
        assert_eq!(between(step), one, "{what}");
    }
    let three = vec![("cargo test".to_string(), 3)];
    for (what, step) in [
        (
            "an edit that failed changed nothing",
            row(3, 97, EDIT, "/r/src/a.rs", json!({ "result": "error" })),
        ),
        (
            "a memory file is no new prompt",
            row(
                3,
                97,
                CONTEXT,
                "u-1",
                json!({ "inputs": { "seen": { "memory": "k1:aa" }, "missing": [] } }),
            ),
        ),
        (
            "token counts",
            row(3, 97, "session.usage", "m-1", json!({})),
        ),
    ] {
        assert_eq!(between(step), three, "{what}");
    }
}

#[test]
fn commands_that_only_look_the_same_are_told_apart() {
    let mut elsewhere = failed(2, "cargo test");
    elsewhere.worktree_path = Some("/other".into());
    let in_folder = ran(
        3,
        "cargo test",
        json!({ "result": "error", "cwd": "/r/crates/a" }),
    );
    let cut = |id, hash: &str| {
        ran(
            id,
            "python - <<EOF",
            json!({ "result": "error", "object_truncated": { "hash": hash } }),
        )
    };
    let counts = still_failing(&[
        failed(1, "cargo test"),
        elsewhere,
        in_folder,
        cut(4, "h1"),
        cut(5, "h2"),
        cut(6, "h3"),
    ]);
    assert_eq!(counts.len(), 6, "{counts:?}");
    assert!(counts.iter().all(|(_, count)| *count == 1), "{counts:?}");
}

#[test]
fn subagents_that_each_fail_once_are_not_a_loop() {
    let of = |id, agent: &str| {
        ran(
            id,
            "cargo test",
            json!({ "result": "error", "subagent_id": agent }),
        )
    };
    let working = [peer("working", "live")];
    let scan = scan_rows(&[of(1, "a"), of(2, "b"), of(3, "c")], &working);
    assert!(scan.findings.is_empty());
    // An edit by one of them may be the fix for all.
    let mut rows = vec![of(1, "a"), of(2, "a")];
    rows.push(row(3, 97, EDIT, "/r/a.rs", json!({ "subagent_id": "b" })));
    rows.push(of(4, "a"));
    assert_eq!(still_failing(&rows), [("cargo test".to_string(), 1)]);
}

#[test]
fn a_tool_error_row_says_that_its_call_failed_and_counts_it_once() {
    let call = |id: i64, result: Option<&str>| {
        let mut detail = json!({ "tool_use_id": format!("t-{id}") });
        if let Some(result) = result {
            detail["result"] = result.into();
        }
        ran(id, "cargo test", detail)
    };
    let error = |id: i64, call: i64| {
        row(
            id,
            100 - call.unsigned_abs(),
            TOOL_ERROR,
            &format!("t-{call}"),
            json!({ "tool": "Bash", "error_class": "command_failed" }),
        )
    };
    let rows = [
        call(1, Some("error")),
        call(2, None),
        call(3, None),
        error(11, 1),
        error(12, 2),
        error(13, 3),
    ];
    assert_eq!(still_failing(&rows), [("cargo test".to_string(), 3)]);
    // The same call in two rows is one failure, and errors of other tools are no command.
    let rows = [
        call(1, Some("error")),
        LedgerEvent {
            id: 2,
            ..call(1, Some("error"))
        },
        error(21, 7),
        error(22, 8),
        error(23, 9),
    ];
    assert_eq!(still_failing(&rows), [("cargo test".to_string(), 1)]);
}

#[test]
fn old_failures_that_were_read_in_today_are_no_loop() {
    let day = 24 * 60;
    let rows: Vec<LedgerEvent> = (1..=3)
        .map(|id| {
            let mut old = row(
                id,
                day + 10,
                COMMAND,
                "cargo test",
                json!({ "result": "error" }),
            );
            // Written now, as a first ingest of an old transcript does.
            old.ts_utc = ledger::ids::iso8601_utc(NOW);
            old
        })
        .collect();
    let working = [peer("working", "live")];
    let scan = scan_rows(&rows, &working);
    assert!(scan.findings.is_empty(), "{:?}", scan.findings);
    assert_eq!(scan.detector.status, DetectorStatus::NoData);
    // Nor are failures nobody knows the time of.
    let untimed: Vec<LedgerEvent> = (1..=3)
        .map(|id| {
            ran(
                id,
                "cargo test",
                json!({ "result": "error", "occurred_at_basis": "ingest" }),
            )
        })
        .collect();
    assert!(scan_rows(&untimed, &working).findings.is_empty());
}

#[test]
fn the_loop_of_an_agent_that_has_stopped_is_left_out_and_counted() {
    let rows = [
        failed(1, "cargo test"),
        failed(2, "cargo test"),
        failed(3, "cargo test"),
    ];
    for (state, liveness) in [("idle", "live"), ("blocked", "live"), ("exited", "exited")] {
        let scan = scan_rows(&rows, &[peer(state, liveness)]);
        assert!(scan.findings.is_empty(), "{state}");
        assert!(
            scan.detector.reason.contains("1 loops left out"),
            "{}",
            scan.detector.reason
        );
    }
    // Its session may have two records, of which one is over.
    let scan = scan_rows(&rows, &[peer("exited", "exited"), peer("working", "live")]);
    assert_eq!(scan.findings.len(), 1);
    assert_eq!(scan.findings[0].subject_id, "claude:s");
    assert_eq!(scan.findings[0].branch.as_deref(), Some("main"));
}

#[test]
fn an_old_loop_of_a_session_without_a_peer_is_left_out_and_counted() {
    let old: Vec<LedgerEvent> = (1..=3).map(|id| failed(id, "cargo test")).collect();
    let scan = scan_rows(&old, &[]);
    assert!(scan.findings.is_empty(), "{:?}", scan.findings);
    assert_eq!(scan.detector.status, DetectorStatus::Ok);
    let reason = &scan.detector.reason;
    assert!(
        reason.contains("1 loops left out: no running agent is known"),
        "{reason}"
    );
    // An agent that is known to work may be stuck for hours.
    let scan = scan_rows(&old, &[peer("working", "live")]);
    assert_eq!(scan.findings.len(), 1);

    let new: Vec<LedgerEvent> = (1..=3).map(|id| just_failed(id, "cargo test")).collect();
    let scan = scan_rows(&new, &[]);
    assert_eq!(scan.findings.len(), 1);
    assert_eq!(scan.findings[0].subject_id, "session:s");
}

#[test]
fn a_ledger_that_is_absent_or_unreadable_is_no_data_and_an_error_only_when_it_failed() {
    let config = WatchdogConfig::default();
    let absent = scan_with(NOW, &config, &[], &|_| Ok(None));
    assert_eq!(absent.detector.status, DetectorStatus::NoData);
    assert!(absent.error.is_none());
    let broken = scan_with(NOW, &config, &[], &|_| {
        Err(LedgerError::new("query_failed", "disk I/O error"))
    });
    assert_eq!(broken.detector.status, DetectorStatus::NoData);
    assert!(broken.error.is_some_and(|why| why.contains("disk I/O")));
    // One session that cannot be read does not pass for one without a loop.
    let partly = scan_with(NOW, &config, &[], &|query| {
        if query.session_id.is_some() {
            return Err(LedgerError::new("query_failed", "disk I/O error"));
        }
        Ok(Some(page(vec![failed(1, "cargo test")])))
    });
    assert_eq!(partly.detector.status, DetectorStatus::NoData);
    assert!(partly.error.is_some());
}

#[test]
fn rows_this_build_cannot_read_are_passed_over() {
    let mut garbled = failed(2, "cargo test");
    garbled.detail_json = Some("{not json".into());
    let mut bare = failed(3, "cargo test");
    bare.detail_json = None;
    bare.object = None;
    bare.ts_utc = "never".into();
    // A command that says nothing of its result may have passed.
    assert!(still_failing(&[failed(1, "cargo test"), garbled, bare]).is_empty());
}

#[test]
fn sessions_and_rows_left_unread_are_said() {
    let rows: Vec<LedgerEvent> = (1..=40)
        .map(|id| LedgerEvent {
            session_id: Some(format!("s-{id}")),
            ..failed(id, "cargo test")
        })
        .collect();
    let scan = scan_rows(&rows, &[]);
    assert!(scan.cut);
    assert!(
        scan.detector.reason.contains("8 older sessions not read"),
        "{}",
        scan.detector.reason
    );
    let many: Vec<LedgerEvent> = (1..=1001)
        .map(|id| row(id, 1, COMMAND, "ls", json!({ "result": "ok" })))
        .collect();
    let scan = scan_rows(&many, &[]);
    assert!(scan.cut);
    assert!(scan.detector.reason.contains("were not read"));
}
