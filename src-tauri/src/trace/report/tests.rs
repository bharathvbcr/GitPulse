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

/// Records that the transcripts were read `ago_ms` ago.
fn transcripts_read(repo: &Repo, ago_ms: u64) {
    let pass = ledger::CatchUpRecord {
        completed: true,
        ..ledger::CatchUpRecord::default()
    };
    let at = ledger::ids::now_millis() - ago_ms;
    ledger::record_catch_up(&repo.path, &repo.path, &pass, at).expect("a pass");
}

/// An agent whose memory changes at step 31 and whose step 50 fails, read just now. Returns the
/// repository, the row that shows the change, and the failed step.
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
    transcripts_read(&repo, 0);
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
            "ledger",
            "note",
            "ok",
            "repo_path",
            "suspects",
            "suspects_total",
            "trials",
            "truncated"
        ]
    );
    assert_eq!(answer["ledger"]["stale"], false);
    assert_eq!(answer["ledger"]["stale_reason"], "");
}

fn of_session(repo: &Repo, session: &str, subagent: Option<&str>) -> Value {
    let selectors = Selectors {
        session_id: Some(session.into()),
        subagent_id: subagent.map(str::to_string),
        ..Selectors::default()
    };
    failure_analysis(&repo.path, selectors).expect("an answer")
}

/// The ledger's own rows are new here, as they are where agents write to each other all the time.
#[test]
fn an_answer_says_when_the_transcripts_were_last_read() {
    let (repo, _, failed) = fifty_steps();
    transcripts_read(&repo, 2 * 60 * 60 * 1000);
    let answer = newest(&repo);
    assert_eq!(answer["failure"]["step"], *failed);
    let record = &answer["ledger"];
    assert_eq!(record["stale"], true, "{answer:#}");
    assert_eq!(record["last_catch_up_basis"], "catch_up_state");
    let read_at = record["last_catch_up"].as_str().expect("a time");
    let said = answer["gaps"][0].as_str().expect("a gap");
    assert!(said.contains("were last read into the ledger at"), "{said}");
    assert!(said.contains(read_at), "{said}");
    assert_eq!(answer["gaps_total"], 1);
    assert_eq!(record["stale_reason"], said);

    // With nothing to show it matters as much.
    let nothing = of_session(&repo, "nobody", None);
    assert_eq!(nothing["failure"], Value::Null);
    assert_eq!(nothing["gaps"], answer["gaps"]);
    assert_eq!(nothing["gaps_total"], 1);

    transcripts_read(&repo, 0);
    assert_eq!(newest(&repo)["gaps"], json!([]));
    assert_eq!(of_session(&repo, "nobody", None)["gaps"], json!([]));
}

#[test]
fn a_ledger_whose_transcripts_were_never_read_says_so_but_not_of_a_campaign() {
    let repo = Repo::new();
    let detail = json!({
        "campaign_id": "camp-1", "node_id": "impl", "failure_stage": "timeout",
    });
    repo.row(2, None, "campaign.step", "camp-1/impl", true, detail);
    let unread = "no finished read of the agents' transcripts";
    let answer = newest(&repo);
    assert!(answer["gaps"].to_string().contains(unread), "{answer:#}");
    assert_eq!(answer["ledger"]["stale"], true);
    // What a campaign did is in its own record.
    let asked = Selectors {
        campaign_id: Some("camp-1".into()),
        ..Selectors::default()
    };
    let answer = failure_analysis(&repo.path, asked).expect("an answer");
    assert_eq!(answer["failure"]["step"], "campaign:camp-1/impl");
    assert!(!answer["gaps"].to_string().contains(unread), "{answer:#}");
}

#[test]
fn the_age_of_the_record_comes_first_in_a_list_that_is_full() {
    let id = Link::parse("event:e1").expect("a link");
    let found = Collected::Failure {
        trace: super::super::analyze::Trace {
            steps: vec![Step::new(id.clone(), 1)],
            failure: id,
            gaps: (0..30).map(|n| format!("a gap {n}")).collect(),
        },
        trials: Vec::new(),
        trials_cut: false,
        cut: false,
        passed_since: None,
    };
    let answer = answer("/repo", found, &json!({}), Some("old".into()));
    let gaps = answer["gaps"].as_array().expect("a list");
    assert_eq!(gaps.len(), MAX_GAPS);
    assert_eq!(gaps[0], "old");
    assert!(answer["gaps_total"].as_u64().is_some_and(|n| n > 30));
    assert_eq!(answer["truncated"], true);
}

/// Subagents have their parent's session id, and go on after most failed calls.
#[test]
fn one_subagent_can_be_asked_about_and_one_that_went_on_is_said_to_have() {
    let repo = Repo::new();
    let command = |second: u64, subagent: Option<&str>, ok: bool| {
        let mut detail = json!({ "tool": "Bash", "result": if ok { "ok" } else { "error" } });
        if let Some(subagent) = subagent {
            detail["subagent_id"] = subagent.into();
        }
        let object = format!("step {second}");
        repo.row(second, Some("S"), "session.command", &object, !ok, detail)
    };
    let died = command(10, Some("a7"), false);
    let harmless = command(40, Some("a3"), false);
    for second in 41..50 {
        command(second, Some("a3"), true);
    }
    command(50, None, true);

    for answer in [newest(&repo), of_session(&repo, "S", None)] {
        assert_eq!(answer["failure"]["step"], format!("event:{harmless}"));
        assert_eq!(answer["failure"]["passed_since"], 9);
        let note = "this agent went on: 9 later commands or edits of it passed";
        assert_eq!(answer["note"], note);
    }
    let answer = of_session(&repo, "S", Some("a7"));
    assert_eq!(answer["failure"]["step"], format!("event:{died}"));
    assert_eq!(answer["failure"]["subagent_id"], "a7");
    assert_eq!(answer["failure"]["passed_since"], 0);
    assert_eq!(answer["note"], Value::Null);

    let unknown = of_session(&repo, "S", Some("a9"));
    assert_eq!(unknown["failure"], Value::Null);
    let note = unknown["note"].as_str().expect("a note");
    assert!(note.contains("no step of this subagent"), "{note}");
}

#[test]
fn a_session_without_steps_is_not_said_to_be_without_a_failure() {
    let repo = Repo::new();
    repo.command(1, "A", "make", true);
    // It wrote to another agent, and its transcript was not read.
    let detail = json!({ "from_session": "B", "to_session": "A" });
    repo.row(2, Some("B"), "agent.message", "m1", false, detail);
    let answer = of_session(&repo, "A", None);
    let note = answer["note"].as_str().expect("a note");
    assert!(
        note.starts_with("no step of this session is recorded as failed"),
        "{note}"
    );
    assert!(note.contains("waylode_wait_graph") && note.contains("waylode_watchdog_status"));
    for session in ["B", "nobody"] {
        let answer = of_session(&repo, session, None);
        assert_eq!(answer["available"], true);
        assert_eq!(answer["failure"], Value::Null);
        let note = answer["note"].as_str().expect("a note");
        assert!(note.contains("has no step of this session"), "{note}");
        assert!(!note.contains("is recorded as failed"), "{note}");
    }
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

fn one_replay(failure: &str, changed: &str, step: Option<&str>, baseline: bool) -> NewTrial {
    NewTrial {
        failure: failure.into(),
        changed: changed.into(),
        step: step.map(str::to_string),
        baseline,
        passed: !baseline,
        run: "one".into(),
        recorded_by: "claude-a".into(),
    }
}

/// A command that passed, an edit by another session and the command failing: two `code` suspects.
/// Returns the edit and the failed step.
fn broken_by_an_edit(repo: &Repo) -> (String, String) {
    repo.command(1, "A", "cargo test", true);
    let detail = json!({ "tool": "Edit", "result": "ok" });
    let edit = repo.row(50, Some("C"), "session.edit", "lib.rs", false, detail);
    let failed = repo.command(60, "A", "cargo test", false);
    repo.error(60, "A", "command_failed");
    (format!("event:{edit}"), format!("event:{failed}"))
}

#[test]
fn many_messages_from_one_peer_hide_neither_another_edit_nor_the_replays() {
    let repo = Repo::new();
    for n in 0..40 {
        let detail = json!({ "from_session": "X", "to_session": "A" });
        let id = format!("msg-{n:03}");
        repo.row(2 + n, Some("X"), "agent.message", &id, false, detail);
    }
    let (edit, failed) = broken_by_an_edit(&repo);
    for n in 0..3 {
        for baseline in [false, true] {
            let trial = NewTrial {
                run: format!("{baseline}-{n}"),
                ..one_replay(&failed, "code", Some(edit.as_str()), baseline)
            };
            let said = record_replay(&repo.path, trial).expect("recorded");
            assert_eq!(said["truncated"], false, "{said:#}");
            assert!(said["gaps"].is_array() && said["gaps_total"].is_u64());
        }
    }
    let answer = newest(&repo);
    assert_eq!(answer["truncated"], false, "{answer:#}");
    let first = &answer["suspects"][0];
    assert_eq!(
        (&first["category"], &first["step"], &first["status"]),
        (&json!("code"), &json!(edit), &json!("supported")),
        "{answer:#}"
    );
    let again = NewTrial {
        run: "false-0".into(),
        ..one_replay(&failed, "code", Some(edit.as_str()), false)
    };
    let refused = record_replay(&repo.path, again).expect_err("a repeat");
    assert!(refused.contains("already recorded"), "{refused}");
}

#[test]
fn a_replay_is_refused_when_the_earlier_ones_could_not_all_be_read() {
    let (repo, _, failed) = fifty_steps();
    let rows: Vec<_> = (0..=1000)
        .map(|n| {
            let detail = json!({
                "changed": "memory", "baseline": true, "passed": false, "run": format!("r{n}"),
            });
            ledger::append_queued(Draft {
                repo_path: repo.path.clone(),
                action: trials::ACTION.into(),
                object: Some(failed.clone()),
                detail_json: Some(detail.to_string()),
                ..Draft::default()
            })
            .expect("queued")
        })
        .collect();
    for row in rows {
        row.wait().expect("written");
    }
    // The first one is the one that is not read.
    let trial = NewTrial {
        run: "r0".into(),
        ..one_replay(&failed, "memory", None, true)
    };
    let refused = record_replay(&repo.path, trial).expect_err("not all were read");
    assert!(refused.contains("nothing was recorded"), "{refused}");
}

#[test]
fn a_replay_of_one_of_several_suspects_has_to_name_it() {
    let repo = Repo::new();
    let (edit, failed) = broken_by_an_edit(&repo);
    let of_code = |step, baseline| one_replay(&failed, "code", step, baseline);
    let refused = record_replay(&repo.path, of_code(None, false)).expect_err("which one");
    assert!(
        refused.contains(&edit) && refused.contains(&failed),
        "{refused}"
    );
    assert_eq!(newest(&repo)["trials"], json!([]));

    // A baseline changes nothing, so it has no suspect to name; the refused run is still free.
    let baseline = NewTrial {
        run: "without".into(),
        ..of_code(None, true)
    };
    let said = record_replay(&repo.path, baseline).expect("a baseline");
    assert!(
        !said["gaps"].to_string().contains("without saying which"),
        "{said:#}"
    );
    record_replay(&repo.path, of_code(Some(edit.as_str()), false)).expect("the edit");
}

/// What replays said of a suspect stays with it when another one turns up, or it stops being one.
#[test]
fn a_replay_keeps_the_suspect_it_was_run_for() {
    let repo = Repo::new();
    let statement = |second, id: &str, status: &str| {
        let detail = json!({
            "statement_id": id, "status": status, "handoff_id": "ho-1", "from_session": "B",
            "to_session": "A"
        });
        repo.row(second, Some("B"), "agent.statement", id, false, detail)
    };
    let handoff = json!({
        "handoff_id": "ho-1", "status": "accepted", "from_session": "B", "to_session": "A"
    });
    repo.row(1, Some("B"), "agent.handoff", "ho-1", false, handoff);
    statement(1, "st-1", "unverified");
    statement(1, "st-2", "verified");
    let failed = repo.command(4, "A", "cargo test", false);
    repo.error(4, "A", "command_failed");
    for n in 0..3 {
        for baseline in [false, true] {
            let trial = NewTrial {
                run: format!("{baseline}-{n}"),
                ..one_replay(&failed, "statement", None, baseline)
            };
            let said = record_replay(&repo.path, trial).expect("recorded");
            let step = (!baseline).then_some("statement:st-1");
            assert_eq!(said["recorded"]["step"].as_str(), step, "{said:#}");
        }
    }
    let status = |id: &str| -> Option<String> {
        let answer = newest(&repo);
        let suspects = answer["suspects"].as_array().expect("a list");
        let of = suspects.iter().find(|s| s["step"] == id)?;
        Some(of["status"].as_str().expect("a word").to_string())
    };
    assert_eq!(status("statement:st-1").as_deref(), Some("supported"));
    statement(9, "st-2", "refuted");
    assert_eq!(status("statement:st-1").as_deref(), Some("supported"));
    assert_eq!(status("statement:st-2").as_deref(), Some("suspected"));
    statement(10, "st-1", "verified");
    assert_eq!(status("statement:st-2").as_deref(), Some("suspected"));
}

#[test]
fn a_replay_of_a_failed_handoff_is_recorded_for_that_handoff() {
    let repo = Repo::new();
    let moved = |second, status: &str| {
        let detail = json!({ "status": status, "from_session": "B", "to_session": "A" });
        let failed = status == "failed";
        repo.row(second, Some("A"), "agent.handoff", "ho-1", failed, detail)
    };
    moved(1, "offered");
    moved(2, "accepted");
    let command = repo.command(3, "A", "make", false);
    moved(4, "failed");
    let failure = newest(&repo)["failure"]["step"].clone();
    assert_eq!(failure, "handoff:ho-1");
    let trial = one_replay("handoff:ho-1", "tool_call", None, true);
    let said = record_replay(&repo.path, trial).expect("recorded");
    assert_eq!(said["failure"], failure);
    let answer = newest(&repo);
    assert_eq!(answer["failure"]["step"], failure);
    assert_eq!(answer["trials"][0]["baseline"]["runs"], 1, "{answer:#}");

    // Asked about the work that was handed over, the answer is still what its receiver failed at.
    let of_the_work = Selectors {
        handoff_id: Some("ho-1".into()),
        ..Selectors::default()
    };
    let work = failure_analysis(&repo.path, of_the_work).expect("an answer");
    assert_eq!(work["failure"]["step"], format!("event:{command}"));
}

#[test]
fn a_cancelled_step_is_not_the_newest_failure_and_says_that_it_was_cancelled() {
    let repo = Repo::new();
    let failed = repo.command(1, "A", "make", false);
    let detail = json!({
        "campaign_id": "camp-1", "node_id": "impl", "failure_stage": "cancelled",
    });
    let cancelled = repo.row(2, None, "campaign.step", "camp-1/impl", true, detail);
    assert_eq!(newest(&repo)["failure"]["step"], format!("event:{failed}"));
    let asked = Selectors {
        event_ulid: Some(cancelled),
        ..Selectors::default()
    };
    let answer = failure_analysis(&repo.path, asked).expect("an answer");
    assert_eq!(answer["failure"]["step"], "campaign:camp-1/impl");
    assert_eq!(answer["failure"]["outcome"], "unknown");
    assert_eq!(answer["failure"]["never_ran"], false);
    assert_eq!(
        answer["note"],
        "this step was cancelled, so it has no result"
    );
}
