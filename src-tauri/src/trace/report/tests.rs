// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::trace::collect::tests::Repo;
use crate::trace::inputs::InputKind;

fn newest(repo: &Repo) -> Value {
    failure_analysis(&repo.path, Selectors::default()).expect("an answer")
}

/// The members an answer has, sorted.
fn members(value: &Value) -> Vec<&str> {
    let mut members: Vec<&str> = value
        .as_object()
        .expect("an object")
        .keys()
        .map(String::as_str)
        .collect();
    members.sort_unstable();
    members
}

/// An agent whose memory changes at step 31 and whose step 50 fails. Returns the repository, the
/// row that shows the change, and the failed step.
fn fifty_steps() -> (Repo, String, String) {
    let repo = Repo::new();
    let all = InputKind::ALL.map(|kind| (kind, "first"));
    repo.sees(0, "A", &all);
    let mut change = String::new();
    for n in 1..50 {
        if n == 31 {
            change = repo.sees(n * 10, "A", &[(InputKind::Memory, "second")]);
        } else {
            repo.command(n * 10, "A", &format!("step {n}"), true);
        }
    }
    let failed = repo.command(500, "A", "step 50", false);
    repo.error(500, "A", "command_failed");
    (repo, format!("event:{change}"), format!("event:{failed}"))
}

#[test]
fn step_fifty_fails_because_the_memory_changed_at_step_thirty_one() {
    let (repo, change, failed) = fifty_steps();
    let answer = newest(&repo);
    assert_eq!(answer["ok"], true);
    assert_eq!(answer["available"], true);
    assert_eq!(answer["note"], Value::Null);
    assert_eq!(answer["failure"]["step"], *failed);
    assert_eq!(answer["failure"]["error_class"], "command_failed");
    let first = &answer["suspects"][0];
    assert_eq!(first["category"], "memory", "{answer:#}");
    assert_eq!(first["step"], *change);
    assert_eq!(first["status"], "suspected");
    assert!(first["swap"]
        .as_str()
        .is_some_and(|swap| swap.contains(&change) && swap.contains("everything else")));
    assert_eq!(answer["first_divergence"]["step"], *change);
    assert_eq!(answer["gaps"], json!([]));
    assert_eq!(answer["truncated"], false);
    assert_eq!(
        members(&answer),
        [
            "available",
            "failure",
            "first_divergence",
            "gaps",
            "gaps_total",
            "note",
            "ok",
            "repo_path",
            "suspects",
            "suspects_total",
            "trials",
            "truncated"
        ]
    );
}

#[test]
fn replays_are_recorded_once_each_and_support_the_suspect() {
    let (repo, change, failed) = fifty_steps();
    let trial = |run: &str, baseline| NewTrial {
        failure: failed.clone(),
        changed: "memory".into(),
        step: None,
        baseline,
        passed: !baseline,
        run: run.into(),
        recorded_by: "claude-a".into(),
    };
    for i in 0..3 {
        record_replay(&repo.path, trial(&format!("with-{i}"), false)).expect("recorded");
        let said = record_replay(&repo.path, trial(&format!("without-{i}"), true)).expect("ok");
        assert_eq!(said["recorded"]["recorded_by_basis"], "claimed");
        let verdict = if i < 2 { "inconclusive" } else { "supported" };
        assert_eq!(said["trials"][0]["verdict"], verdict, "{said:#}");
    }
    let again = record_replay(&repo.path, trial("with-0", false)).expect_err("a repeat");
    assert!(again.contains("already recorded"), "{again}");

    // A failed replay is a failed row, and is not taken for the newest failure.
    let answer = newest(&repo);
    assert_eq!(answer["failure"]["step"], *failed);
    let first = &answer["suspects"][0];
    assert_eq!(
        (&first["step"], &first["status"]),
        (&json!(change), &json!("supported"))
    );
    assert_eq!(answer["trials"][0]["needed"], Value::Null);

    // The row says what it is about.
    let query = ledger::EventQuery {
        action: Some(trials::ACTION.into()),
        ..ledger::EventQuery::default()
    };
    let page = ledger::query_readonly_page(&repo.path, &query, ledger::PAGE_MAX_BYTES)
        .expect("read")
        .expect("a ledger");
    assert_eq!(page.events.len(), 6);
    let detail: Value =
        serde_json::from_str(page.events[0].detail_json.as_deref().expect("a detail"))
            .expect("json");
    assert_eq!(detail["caused_by"], json!([failed]));
}

#[test]
fn a_replay_of_nothing_or_with_a_broken_field_is_refused_and_leaves_no_row() {
    let (repo, _, failed) = fifty_steps();
    let good = NewTrial {
        failure: failed,
        changed: "memory".into(),
        step: None,
        baseline: false,
        passed: true,
        run: "r".into(),
        recorded_by: "x".into(),
    };
    let passed = repo.command(600, "A", "fine", true);
    for bad in [
        NewTrial {
            failure: "01JZZZZZZZZZZZZZZZZZZZZZZZ".into(),
            ..good.clone()
        },
        NewTrial {
            failure: passed,
            ..good.clone()
        },
        NewTrial {
            changed: "weather".into(),
            ..good.clone()
        },
        NewTrial {
            run: "a\nb".into(),
            ..good.clone()
        },
        NewTrial {
            recorded_by: String::new(),
            ..good.clone()
        },
        NewTrial {
            step: Some("event:unknown".into()),
            ..good.clone()
        },
    ] {
        assert!(record_replay(&repo.path, bad.clone()).is_err(), "{bad:?}");
    }
    assert_eq!(newest(&repo)["trials"], json!([]));
}

#[test]
fn a_refuted_statement_in_another_sessions_handoff_is_the_cause() {
    let repo = Repo::new();
    let statement = |second, status: &str, from: &str| {
        let detail = json!({
            "statement_id": "st-1", "status": status, "handoff_id": "ho-1", "from_session": from
        });
        repo.row(second, Some(from), "agent.statement", "st-1", false, detail)
    };
    repo.command(1, "B", "cargo test", true);
    repo.row(
        2,
        Some("B"),
        "agent.handoff",
        "ho-1",
        false,
        json!({ "handoff_id": "ho-1", "status": "offered", "from_session": "B", "to_session": "A" }),
    );
    statement(2, "unverified", "B");
    repo.command(3, "A", "cargo build", true);
    repo.command(4, "A", "cargo test", false);
    repo.error(4, "A", "command_failed");
    let category = |answer: &Value| answer["suspects"][0]["category"].clone();
    let before = newest(&repo);
    let weak = before["suspects"].as_array().expect("a list");
    assert!(weak.iter().all(|s| s["confidence"] == "low"), "{before:#}");

    // Somebody else checks it after the failure.
    statement(9, "refuted", "C");
    let answer = newest(&repo);
    assert_eq!(category(&answer), "statement", "{answer:#}");
    let first = &answer["suspects"][0];
    assert_eq!(first["step"], "statement:st-1");
    assert_eq!(first["confidence"], "high");
    assert_eq!(first["status"], "suspected");
    assert_eq!(answer["first_divergence"]["step"], "statement:st-1");
}

#[test]
fn without_a_ledger_the_answer_says_so_and_nothing_is_made() {
    let repo = Repo::new();
    let answer = newest(&repo);
    assert_eq!(answer["ok"], true);
    assert_eq!(answer["available"], false);
    assert!(answer["note"]
        .as_str()
        .is_some_and(|note| note.contains("no ledger")));
    assert!(!ledger::is_initialised(&repo.path));
    let key = crate::trace::digest::key_path(std::path::Path::new(&repo.path)).expect("a path");
    assert!(!key.exists());
    let refused = record_replay(
        &repo.path,
        NewTrial {
            failure: "01JZZZZZZZZZZZZZZZZZZZZZZZ".into(),
            changed: "memory".into(),
            run: "r".into(),
            recorded_by: "x".into(),
            ..NewTrial::default()
        },
    );
    assert!(refused.is_err());
    assert!(!ledger::is_initialised(&repo.path));
}

#[test]
fn a_ledger_without_a_failure_is_an_answer_and_an_unknown_event_is_not() {
    let repo = Repo::new();
    let passed = repo.command(1, "A", "make", true);
    let answer = newest(&repo);
    assert_eq!(answer["available"], true);
    assert_eq!(answer["failure"], Value::Null);
    assert_eq!(answer["note"], "no failed event is recorded");
    let of = |ulid: &str| {
        failure_analysis(
            &repo.path,
            Selectors {
                event_ulid: Some(ulid.into()),
                ..Selectors::default()
            },
        )
    };
    assert_eq!(
        of(&passed).expect("an answer")["note"],
        "this step is recorded as passed"
    );
    assert!(of("01JZZZZZZZZZZZZZZZZZZZZZZZ").is_err());
}

#[test]
fn a_repository_nobody_approved_is_read_only_when_it_runs_nothing_and_never_recorded_in() {
    use crate::procguard::LockedSpawn;
    let dir = tempfile::tempdir().expect("a folder");
    let init = crate::test_support::pinned_git_command()
        .args(["init", "-q"])
        .arg(dir.path())
        .status_locked()
        .expect("git init");
    assert!(init.success());
    let root = dir.path().to_string_lossy().into_owned();
    let read = failure_analysis(&root, Selectors::default()).expect("an answer");
    assert_eq!(read["available"], false);
    let trial = NewTrial {
        failure: "01JZZZZZZZZZZZZZZZZZZZZZZZ".into(),
        changed: "memory".into(),
        run: "r".into(),
        recorded_by: "x".into(),
        ..NewTrial::default()
    };
    let refused = record_replay(&root, trial).expect_err("not approved");
    assert!(refused.contains("approv"), "{refused}");
    crate::test_support::name_a_program(dir.path());
    assert!(failure_analysis(&root, Selectors::default()).is_err());
}
