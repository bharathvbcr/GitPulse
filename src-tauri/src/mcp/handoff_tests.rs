// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! End-to-end tests of `waylode_agent_handoff` and `waylode_agent_result` through the tool dispatcher.

use super::a2a::{StandInProcess, TestAncestor};
use super::handle_tool_call;
use crate::engine::agent_bus::{post_thread_message, MessageOrigin};
use crate::engine::git_cli::git_text;
use crate::test_support::git_in;
use serde_json::{json, Value};
use std::ops::Not;

/// The peer id the fixture's receiver is stored under on a handoff row.
const WORKER: &str = "agy:11111111-2222-4333-8444-666666666666";

struct Fixture {
    dir: tempfile::TempDir,
    repo: String,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("tempdir");
    git_in(dir.path(), &["init", "-q", "-b", "main"]);
    std::fs::write(dir.path().join("tracked.txt"), "one\n").unwrap();
    git_in(dir.path(), &["add", "."]);
    git_in(dir.path(), &["commit", "-q", "-m", "base"]);
    let repo = dir.path().to_string_lossy().into_owned();
    // The receiver, registered so the handoff has a peer to resolve.
    handle_tool_call(
        "waylode_agent_register",
        &json!({
            "repo_path": repo,
            "provider": "agy",
            "surface": "terminal",
            "provider_session_id": "11111111-2222-4333-8444-666666666666",
            "terminal_session_id": "term-handoff-1",
            "role": "handoff-worker",
            "wake_mode": "boundary",
            "pid": std::process::id(),
        }),
    )
    .expect("register the receiver");
    Fixture { dir, repo }
}

fn git(fx: &Fixture, args: &[&str]) -> String {
    git_text(fx.dir.path(), args)
        .expect("git")
        .trim()
        .to_string()
}

fn handoff(fx: &Fixture, extra: Value) -> Result<Value, String> {
    let mut args = json!({
        "repo_path": fx.repo,
        "from_peer": "claude:lead",
        "to_peer": "handoff-worker",
        "title": "Finish the parser",
        "acceptance": ["parser tests pass"],
    });
    for (key, value) in extra.as_object().unwrap() {
        args[key] = value.clone();
    }
    handle_tool_call("waylode_agent_handoff", &args)
}

fn result(
    fx: &Fixture,
    handoff_id: &str,
    status: &str,
    head: Option<&str>,
) -> Result<Value, String> {
    result_as(fx, WORKER, handoff_id, status, head)
}

fn result_as(
    fx: &Fixture,
    from_peer: &str,
    handoff_id: &str,
    status: &str,
    head: Option<&str>,
) -> Result<Value, String> {
    let mut args = json!({
        "repo_path": fx.repo,
        "from_peer": from_peer,
        "handoff_id": handoff_id,
        "status": status,
        "summary": "Worked on it.",
        "evidence": ["cargo test"],
    });
    if let Some(head) = head {
        args["head_oid"] = json!(head);
    }
    handle_tool_call("waylode_agent_result", &args)
}

#[test]
fn a_handoff_with_uncommitted_work_posts_an_envelope_and_leaves_the_sender_alone() {
    let fx = fixture();
    std::fs::write(fx.dir.path().join("tracked.txt"), "one\ntwo\n").unwrap();
    std::fs::write(fx.dir.path().join("new.txt"), "fresh\n").unwrap();
    let before = git(&fx, &["status", "--porcelain"]);
    let head = git(&fx, &["rev-parse", "HEAD"]);

    let out = handoff(
        &fx,
        json!({"include_uncommitted": true, "files": ["new.txt"], "handoff_id": "ho-e2e-1"}),
    )
    .expect("handoff");
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(out["thread_key"], "handoff-ho-e2e-1");
    assert_eq!(out["base_oid"], head);
    // This clone has no remote, so whether another could fetch the base is not known.
    assert!(out["base_on_remote"].is_null(), "{out}");
    assert!(
        out["base_on_remote_note"]
            .as_str()
            .is_some_and(|why| why.contains("remote")),
        "{out}"
    );
    assert_eq!(out["work_ref"], "refs/waylode/handoffs/ho-e2e-1");
    let work_oid = out["work_oid"].as_str().unwrap();
    assert_eq!(
        git(&fx, &["rev-parse", "refs/waylode/handoffs/ho-e2e-1"]),
        work_oid
    );
    assert_eq!(git(&fx, &["show", &format!("{work_oid}:new.txt")]), "fresh");
    assert_eq!(out["message"]["kind"], "handoff");
    assert_eq!(out["message"]["thread_key"], "handoff-ho-e2e-1");
    let body: Value = serde_json::from_str(out["message"]["body"].as_str().unwrap()).unwrap();
    assert_eq!(body["base_oid"], head);
    assert_eq!(body["work_oid"], work_oid);
    assert_eq!(body["acceptance"], json!(["parser tests pass"]));
    assert_eq!(
        git(&fx, &["status", "--porcelain"]),
        before,
        "the sender's tree and index are untouched"
    );
    assert_eq!(git(&fx, &["rev-parse", "HEAD"]), head);
    // The receiver's mailbox delivery is the one waylode_agent_send gives.
    assert!(
        out["mailbox"].is_object() && out["delivery_outcome"].is_string(),
        "{out}"
    );

    // The same id is not reused for a second snapshot.
    let again = handoff(
        &fx,
        json!({"include_uncommitted": true, "handoff_id": "ho-e2e-1"}),
    );
    assert!(again.is_err(), "{again:?}");
}

#[test]
fn a_handoff_needs_acceptance_and_a_known_peer_and_leaves_no_ref_when_it_fails() {
    let fx = fixture();
    let no_criteria = handoff(&fx, json!({"acceptance": []})).unwrap_err();
    assert!(no_criteria.contains("acceptance"), "{no_criteria}");
    let nobody = handoff(
        &fx,
        json!({"to_peer": "nobody-here", "include_uncommitted": true, "handoff_id": "ho-fail-1"}),
    );
    assert!(nobody.is_err(), "{nobody:?}");
    let refs = git(&fx, &["for-each-ref", "refs/waylode/handoffs/"]);
    assert!(
        refs.is_empty(),
        "a failed post must not keep its snapshot ref: {refs}"
    );
    let reserved = handoff(&fx, json!({"from_peer": "developer"})).unwrap_err();
    assert!(reserved.contains("reserved"), "{reserved}");
}

#[test]
fn done_is_accepted_only_for_a_commit_that_descends_from_the_stored_base() {
    let fx = fixture();
    handoff(&fx, json!({"handoff_id": "ho-res-1"})).expect("handoff");

    std::fs::write(fx.dir.path().join("tracked.txt"), "child\n").unwrap();
    git_in(fx.dir.path(), &["commit", "-q", "-am", "child"]);
    let child = git(&fx, &["rev-parse", "HEAD"]);
    // A commit that exists but is unrelated to the handoff's base.
    git_in(fx.dir.path(), &["checkout", "-q", "--orphan", "unrelated"]);
    git_in(
        fx.dir.path(),
        &["commit", "-q", "--allow-empty", "-m", "unrelated root"],
    );
    let unrelated = git(&fx, &["rev-parse", "HEAD"]);

    for (what, head) in [
        ("an abbreviation", Some(&child[..12])),
        (
            "an unknown commit",
            Some("9999999999999999999999999999999999999999"),
        ),
        ("an unrelated root", Some(unrelated.as_str())),
        ("no head at all", None),
    ] {
        let err = result(&fx, "ho-res-1", "done", head).unwrap_err();
        assert!(!err.is_empty(), "{what} must be refused");
    }
    let unrelated_err = result(&fx, "ho-res-1", "done", Some(&unrelated)).unwrap_err();
    assert!(
        unrelated_err.contains("does not descend"),
        "{unrelated_err}"
    );
    assert!(
        crate::engine::agent_bus::read_thread_messages(&fx.repo, Some("handoff-ho-res-1"), None, 0)
            .unwrap()
            .messages
            .iter()
            .all(|m| m.kind != "result"),
        "a refused result posts nothing"
    );

    let ok = result(&fx, "ho-res-1", "done", Some(&child)).expect("verified done");
    assert_eq!(ok["verified"], true, "{ok}");
    assert_eq!(ok["message"]["kind"], "result");
    assert_eq!(ok["message"]["thread_key"], "handoff-ho-res-1");
    assert_eq!(ok["to_peer"], "claude:lead");
    assert!(
        ok["message"]["hop"].as_u64().unwrap() >= 2,
        "a reply carries the hop on: {ok}"
    );
    let body: Value = serde_json::from_str(ok["message"]["body"].as_str().unwrap()).unwrap();
    assert_eq!(body["status"], "done");
    assert_eq!(body["head_oid"], child);

    // A result that claims no completion is reported as unverified, not refused.
    let blocked = result(&fx, "ho-res-1", "blocked", None).expect("blocked");
    assert_eq!(blocked["verified"], false);
    assert!(!blocked["reasons"].as_array().unwrap().is_empty());
    assert!(
        result(&fx, "ho-res-1", "finished", None).is_err(),
        "unknown status"
    );
    assert!(
        result(&fx, "ho-missing", "blocked", None).is_err(),
        "unknown handoff"
    );
}

#[test]
fn done_is_refused_when_the_stored_handoff_has_no_base() {
    let fx = fixture();
    // A handoff row from before envelopes: it names no base_oid, and the result cannot supply one.
    post_thread_message(
        &fx.repo,
        MessageOrigin::Agent,
        "claude:lead",
        Some(WORKER),
        Some("handoff-legacy-1"),
        "ask",
        r#"{"task_id":"t","steps":["do it"]}"#,
        None,
    )
    .unwrap();
    let head = git(&fx, &["rev-parse", "HEAD"]);
    let err = result(&fx, "legacy-1", "done", Some(&head)).unwrap_err();
    assert!(err.contains("no base_oid"), "{err}");
}

fn ref_exists(fx: &Fixture, id: &str) -> bool {
    git_text(
        fx.dir.path(),
        &["for-each-ref", &format!("refs/waylode/handoffs/{id}")],
    )
    .expect("for-each-ref")
    .trim()
    .is_empty()
    .not()
}

fn commit_child(fx: &Fixture) -> String {
    std::fs::write(fx.dir.path().join("tracked.txt"), "child\n").unwrap();
    git_in(fx.dir.path(), &["commit", "-q", "-am", "child"]);
    git(fx, &["rev-parse", "HEAD"])
}

#[test]
fn only_the_addressed_peer_may_answer_and_only_the_delegator_may_cancel() {
    let fx = fixture();
    handoff(&fx, json!({"handoff_id": "ho-auth-1"})).expect("handoff");
    for status in ["blocked", "cancelled", "failed"] {
        let err = result_as(&fx, "agy:intruder", "ho-auth-1", status, None).unwrap_err();
        assert!(err.contains("addressed"), "{status}: {err}");
    }
    // The delegator is not the addressee: it may cancel, and nothing else.
    for status in ["blocked", "failed"] {
        let err = result_as(&fx, "claude:lead", "ho-auth-1", status, None).unwrap_err();
        assert!(err.contains("addressed"), "{status}: {err}");
    }
    assert!(
        crate::engine::agent_bus::read_thread_messages(
            &fx.repo,
            Some("handoff-ho-auth-1"),
            None,
            0
        )
        .unwrap()
        .messages
        .iter()
        .all(|m| m.kind != "result"),
        "a refused result posts nothing"
    );
    let cancelled = result_as(&fx, "claude:lead", "ho-auth-1", "cancelled", None).expect("cancel");
    assert_eq!(
        cancelled["to_peer"], WORKER,
        "a cancellation tells the worker, not the delegator itself: {cancelled}"
    );
    let own = result(&fx, "ho-auth-1", "blocked", None).expect("the addressee answers");
    assert_eq!(own["to_peer"], "claude:lead");
}

/// The record of an ended handoff may have made room for a newer one. How it ended still counts.
#[test]
fn an_ended_handoff_whose_record_made_room_is_not_cancelled_again() {
    let fx = fixture();
    handoff(&fx, json!({"handoff_id": "ho-gone-1"})).expect("handoff");
    let path = fx.dir.path().join(".git/gitpulse/lanes/handoffs.json");
    let mut state: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    state["handoffs"] = json!([]);
    state["dropped"] = json!([{"handoff_id": "ho-gone-1", "status": "declined"}]);
    std::fs::write(&path, state.to_string()).unwrap();

    let err = result_as(&fx, "claude:lead", "ho-gone-1", "cancelled", None).unwrap_err();
    assert!(
        err.contains("this one is declined"),
        "the refusal does not say how the handoff ended"
    );
    let late = result(&fx, "ho-gone-1", "blocked", None).expect("the addressee may still answer");
    let note = late["record_note"].as_str().unwrap();
    assert!(note.contains("its end stays declined"), "{note}");

    // One that only the clock ended takes the result it was waiting for.
    state["dropped"] =
        json!([{"handoff_id": "ho-gone-1", "status": "cancelled", "by_clock": true}]);
    std::fs::write(&path, state.to_string()).unwrap();
    let late = result(&fx, "ho-gone-1", "failed", None).expect("the addressee reports");
    let note = late["record_note"].as_str().unwrap();
    assert!(note.contains("the handoff counts as failed"), "{note}");
    assert_eq!(thread_status(&fx, "ho-gone-1"), "failed");
}

#[test]
fn done_needs_commits_ahead_unless_the_handoff_shared_no_work_and_the_result_has_evidence() {
    let fx = fixture();
    let base = git(&fx, &["rev-parse", "HEAD"]);
    std::fs::write(fx.dir.path().join("tracked.txt"), "one\nwip\n").unwrap();
    handoff(
        &fx,
        json!({"handoff_id": "ho-ahead-w", "include_uncommitted": true}),
    )
    .expect("with work");
    handoff(&fx, json!({"handoff_id": "ho-ahead-n"})).expect("without work");

    let with_work = result(&fx, "ho-ahead-w", "done", Some(&base)).unwrap_err();
    assert!(with_work.contains("commits_ahead"), "{with_work}");

    let mut args = json!({
        "repo_path": fx.repo, "from_peer": WORKER, "handoff_id": "ho-ahead-n",
        "status": "done", "head_oid": base, "summary": "Nothing to change.",
    });
    let no_evidence = handle_tool_call("waylode_agent_result", &args).unwrap_err();
    assert!(no_evidence.contains("commits_ahead"), "{no_evidence}");
    args["evidence"] = json!(["reviewed the parser, no change needed"]);
    let ok = handle_tool_call("waylode_agent_result", &args).expect("evidence-backed no-op");
    assert_eq!(ok["commits_ahead"], 0, "{ok}");
    assert_eq!(ok["verified"], true);

    let child = commit_child(&fx);
    handoff(&fx, json!({"handoff_id": "ho-ahead-c"})).expect("handoff at child");
    let grown = result(&fx, "ho-ahead-c", "done", Some(&child)).expect("done at base of this one");
    assert_eq!(grown["commits_ahead"], 0, "{grown}");
}

#[test]
fn a_commit_ahead_of_the_base_reports_how_many() {
    let fx = fixture();
    handoff(&fx, json!({"handoff_id": "ho-count-1"})).expect("handoff");
    commit_child(&fx);
    std::fs::write(fx.dir.path().join("tracked.txt"), "child2\n").unwrap();
    git_in(fx.dir.path(), &["commit", "-q", "-am", "child2"]);
    let head = git(&fx, &["rev-parse", "HEAD"]);
    let ok = result(&fx, "ho-count-1", "done", Some(&head)).expect("done");
    assert_eq!(ok["commits_ahead"], 2, "{ok}");
}

#[test]
fn the_snapshot_ref_goes_with_a_verified_done_or_a_cancellation_and_stays_for_blocked() {
    let fx = fixture();
    std::fs::write(fx.dir.path().join("tracked.txt"), "one\nwip\n").unwrap();
    handoff(
        &fx,
        json!({"handoff_id": "ho-ref-d", "include_uncommitted": true}),
    )
    .expect("d");
    handoff(
        &fx,
        json!({"handoff_id": "ho-ref-c", "include_uncommitted": true}),
    )
    .expect("c");
    assert!(ref_exists(&fx, "ho-ref-d") && ref_exists(&fx, "ho-ref-c"));

    result(&fx, "ho-ref-d", "blocked", None).expect("blocked");
    assert!(
        ref_exists(&fx, "ho-ref-d"),
        "a blocked handoff keeps its snapshot"
    );
    // Refused done keeps it too: nothing was verified.
    let base = git(&fx, &["rev-parse", "HEAD"]);
    assert!(result(&fx, "ho-ref-d", "done", Some(&base)).is_err());
    assert!(ref_exists(&fx, "ho-ref-d"));
    std::fs::write(fx.dir.path().join("tracked.txt"), "child\n").unwrap();
    git_in(fx.dir.path(), &["commit", "-q", "-am", "child"]);
    let head = git(&fx, &["rev-parse", "HEAD"]);
    result(&fx, "ho-ref-d", "done", Some(&head)).expect("verified done");
    assert!(
        !ref_exists(&fx, "ho-ref-d"),
        "a verified done drops the snapshot"
    );

    result_as(&fx, "claude:lead", "ho-ref-c", "cancelled", None).expect("cancel");
    assert!(
        !ref_exists(&fx, "ho-ref-c"),
        "a cancellation drops the snapshot"
    );
}

#[test]
fn a_verified_result_is_stored_with_how_it_closed_and_what_was_checked() {
    let fx = fixture();
    handoff(&fx, json!({"handoff_id": "ho-closed-1"})).expect("offer");
    let open = record(&fx, "ho-closed-1");
    assert!(open.get("closed_by").is_none() && open.get("verified").is_none());
    let head = commit_child(&fx);
    result(&fx, "ho-closed-1", "done", Some(&head)).expect("verified done");
    let stored = record(&fx, "ho-closed-1");
    assert_eq!(stored["status"], "completed");
    assert_eq!(stored["closed_by"], "agent_result");
    assert_eq!(stored["verified"], true);
    assert_eq!(stored["commits_ahead"], 1);
}

#[test]
fn a_secret_like_or_ignored_file_is_refused_and_leaves_no_ref() {
    let fx = fixture();
    std::fs::write(fx.dir.path().join(".gitignore"), "build/\n").unwrap();
    git_in(fx.dir.path(), &["add", ".gitignore"]);
    git_in(fx.dir.path(), &["commit", "-q", "-m", "ignore"]);
    std::fs::create_dir(fx.dir.path().join("build")).unwrap();
    std::fs::write(fx.dir.path().join("build/out.txt"), "x\n").unwrap();
    std::fs::write(fx.dir.path().join(".env"), "TOKEN=1\n").unwrap();
    for (file, expect) in [
        (".env", "secret"),
        ("build/out.txt", "ignored"),
        ("../up", "escapes"),
    ] {
        let err = handoff(
            &fx,
            json!({"include_uncommitted": true, "files": [file], "handoff_id": "ho-safe-1"}),
        )
        .unwrap_err();
        assert!(err.contains(expect), "{file}: {err}");
        assert!(!ref_exists(&fx, "ho-safe-1"), "{file}: no ref is kept");
    }
}

#[cfg(unix)]
#[test]
fn force_ignored_shares_an_ignored_file_but_never_a_secret_like_one() {
    use crate::harness::host_route::tests::sent::{
        recorder, recorder_unless, HOST_ACTION, NOT_AN_AGENTS,
    };
    use crate::harness::sidecar::{bind_test_binary, test_serial};
    let fx = fixture();
    let serial = test_serial();
    let (allowing, refusing) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let binary = bind_test_binary(&serial, recorder(allowing.path(), HOST_ACTION));
    std::fs::write(fx.dir.path().join(".gitignore"), "build/\n.env\n").unwrap();
    git_in(fx.dir.path(), &["add", ".gitignore"]);
    git_in(fx.dir.path(), &["commit", "-q", "-m", "ignore"]);
    std::fs::create_dir(fx.dir.path().join("build")).unwrap();
    std::fs::write(fx.dir.path().join("build/out.txt"), "x\n").unwrap();
    std::fs::write(fx.dir.path().join(".env"), "TOKEN=1\n").unwrap();

    let err = handoff(
        &fx,
        json!({"include_uncommitted": true, "files": [".env"], "force_ignored": true, "handoff_id": "ho-force-1"}),
    )
    .unwrap_err();
    assert!(err.contains("secret"), "{err}");
    assert!(!ref_exists(&fx, "ho-force-1"), "no ref is kept");

    let out = handoff(
        &fx,
        json!({"include_uncommitted": true, "files": ["build/out.txt"], "force_ignored": true, "handoff_id": "ho-force-2"}),
    )
    .expect("an ignored file is shared when forced");
    let work_oid = out["work_oid"].as_str().unwrap();
    assert_eq!(
        git(&fx, &["show", &format!("{work_oid}:build/out.txt")]),
        "x"
    );
    drop(binary);

    // Forced, so not Waylode's own command: Manvi refuses it from an agent, and
    // nothing is kept.
    let _binary = bind_test_binary(
        &serial,
        recorder_unless(
            refusing.path(),
            HOST_ACTION,
            "git update-ref",
            NOT_AN_AGENTS,
        ),
    );
    let err = handoff(
        &fx,
        json!({"include_uncommitted": true, "files": ["build/out.txt"], "force_ignored": true, "handoff_id": "ho-force-3"}),
    )
    .unwrap_err();
    assert!(err.contains("in the Waylode app"), "{err}");
    assert!(!ref_exists(&fx, "ho-force-3"), "no ref is kept");
}

#[test]
fn deadbranch_inventory_and_proposal_sweeper_leave_handoff_refs_alone() {
    let fx = fixture();
    std::fs::write(fx.dir.path().join("tracked.txt"), "one\nwip\n").unwrap();
    handoff(
        &fx,
        json!({"handoff_id": "ho-scan-1", "include_uncommitted": true}),
    )
    .expect("handoff");
    let before = git(&fx, &["rev-parse", "refs/waylode/handoffs/ho-scan-1"]);

    let scan = crate::engine::deadbranch::scan_stale_branches(
        &fx.repo,
        &crate::engine::deadbranch::DeadbranchConfig::default(),
    )
    .expect("deadbranch scan");
    assert!(
        scan.branches.iter().all(|b| !b.name.contains("handoffs")),
        "a handoff ref is not a branch candidate"
    );
    let inventory = scan.non_standard_refs.expect("inventory");
    assert!(
        inventory
            .namespaces
            .iter()
            .all(|n| !n.namespace.contains("waylode")),
        "the inventory does not list a handoff ref as stray: {inventory:?}"
    );
    crate::engine::land_proposals::ProposalSweeper::default()
        .sweep_branch(fx.dir.path(), "main")
        .expect("proposal sweep");
    assert_eq!(
        git(&fx, &["rev-parse", "refs/waylode/handoffs/ho-scan-1"]),
        before,
        "no scanner or sweeper touched the handoff ref"
    );
}

// ── one tool, one record, one result path ────────────────────────────────────────────

fn act(fx: &Fixture, action: &str, id: &str, actor: &str, extra: Value) -> Result<Value, String> {
    let mut args = json!({
        "repo_path": fx.repo,
        "action": action,
        "handoff_id": id,
        "actor_peer": actor,
    });
    for (key, value) in extra.as_object().unwrap() {
        args[key] = value.clone();
    }
    handle_tool_call("waylode_agent_handoff", &args)
}

fn records(fx: &Fixture, extra: Value) -> Vec<Value> {
    let mut args = json!({ "repo_path": fx.repo, "action": "list" });
    for (key, value) in extra.as_object().unwrap() {
        args[key] = value.clone();
    }
    handle_tool_call("waylode_agent_handoff", &args).expect("list")["handoffs"]
        .as_array()
        .expect("handoffs")
        .clone()
}

fn record(fx: &Fixture, id: &str) -> Value {
    records(fx, json!({}))
        .into_iter()
        .find(|r| r["handoff_id"] == id)
        .unwrap_or_else(|| panic!("no record for {id}"))
}

fn thread_status(fx: &Fixture, id: &str) -> String {
    crate::engine::agent_bus::list_inbox_threads(&fx.repo, None, None)
        .expect("threads")
        .into_iter()
        .find(|t| t.thread_key == format!("handoff-{id}"))
        .unwrap_or_else(|| panic!("no thread for {id}"))
        .status
}

fn thread_kinds(fx: &Fixture, id: &str) -> Vec<String> {
    crate::engine::agent_bus::read_thread_messages(
        &fx.repo,
        Some(&format!("handoff-{id}")),
        None,
        0,
    )
    .expect("thread")
    .messages
    .into_iter()
    .map(|m| m.kind)
    .collect()
}

#[test]
fn one_tool_offers_lists_accepts_and_completes_one_record_over_one_envelope_thread() {
    let fx = fixture();
    std::fs::write(fx.dir.path().join("tracked.txt"), "one\nwip\n").unwrap();
    let offered = handoff(
        &fx,
        json!({
            "handoff_id": "ho-one-1", "include_uncommitted": true,
            "steps": ["read the parser"], "notes": "mind the lexer",
        }),
    )
    .expect("a missing action is an offer");
    assert_eq!(offered["handoff"]["status"], "offered", "{offered}");
    let stored = record(&fx, "ho-one-1");
    assert_eq!(stored["work_ref"], offered["work_ref"], "{stored}");
    assert_eq!(stored["work_oid"], offered["work_oid"], "{stored}");
    assert!(stored["work_ref"].is_string(), "{stored}");
    assert_eq!(
        stored["acceptance"],
        json!(["parser tests pass"]),
        "{stored}"
    );
    assert_eq!(stored["steps"], json!(["read the parser"]), "{stored}");
    assert_eq!(stored["notes"], "mind the lexer", "{stored}");
    assert_eq!(
        stored["to_peer"], WORKER,
        "the record names the resolved addressee"
    );
    assert_eq!(
        thread_kinds(&fx, "ho-one-1"),
        ["handoff"],
        "one envelope row, nothing else"
    );
    assert_eq!(
        crate::engine::handoff::find_handoff_message(&fx.repo, "ho-one-1")
            .unwrap()
            .expect("the offer")
            .msg_id
            .as_deref(),
        Some("ho-one-1")
    );
    assert!(records(&fx, json!({"status": "completed"})).is_empty());

    let wrong = act(&fx, "accept", "ho-one-1", "agy:intruder", json!({})).unwrap_err();
    assert!(wrong.contains("addressee"), "{wrong}");
    act(&fx, "accept", "ho-one-1", WORKER, json!({})).expect("the addressee accepts");
    assert_eq!(record(&fx, "ho-one-1")["status"], "accepted");
    act(&fx, "progress", "ho-one-1", WORKER, json!({})).expect("progress");
    assert_eq!(record(&fx, "ho-one-1")["status"], "in_progress");
    assert_eq!(
        crate::engine::handoff::find_handoff_message(&fx.repo, "ho-one-1")
            .unwrap()
            .expect("still the offer")
            .kind,
        "handoff",
        "a transition never replaces the offer a result is verified against"
    );
    assert_eq!(thread_status(&fx, "ho-one-1"), "open");

    std::fs::write(fx.dir.path().join("tracked.txt"), "child\n").unwrap();
    git_in(fx.dir.path(), &["commit", "-q", "-am", "child"]);
    let head = git(&fx, &["rev-parse", "HEAD"]);
    let done = act(
        &fx,
        "complete",
        "ho-one-1",
        WORKER,
        json!({"head_commit": head, "result_summary": "Parser done.", "evidence": ["cargo test"]}),
    )
    .expect("verified complete");
    assert_eq!(done["verified"], true, "{done}");
    assert_eq!(done["commits_ahead"], 1, "{done}");
    assert_eq!(record(&fx, "ho-one-1")["status"], "completed");
    assert_eq!(record(&fx, "ho-one-1")["result_summary"], "Parser done.");
    assert!(
        !ref_exists(&fx, "ho-one-1"),
        "a verified done drops the snapshot"
    );
    assert_eq!(records(&fx, json!({"status": "completed"})).len(), 1);
    assert_eq!(thread_status(&fx, "ho-one-1"), "answered");
}

#[test]
fn a_blocked_handoff_stays_open_keeps_its_snapshot_and_can_resume() {
    let fx = fixture();
    std::fs::write(fx.dir.path().join("tracked.txt"), "one\nwip\n").unwrap();
    handoff(
        &fx,
        json!({"handoff_id": "ho-blk-1", "include_uncommitted": true}),
    )
    .expect("offer");
    let blocked = act(
        &fx,
        "block",
        "ho-blk-1",
        WORKER,
        json!({"result_summary": "Waiting on the lexer owner."}),
    )
    .expect("a block is a result, even straight from offered");
    assert_eq!(blocked["to_peer"], "claude:lead", "{blocked}");
    assert_eq!(record(&fx, "ho-blk-1")["status"], "blocked");
    assert!(
        ref_exists(&fx, "ho-blk-1"),
        "a blocked handoff keeps its snapshot"
    );
    assert_eq!(thread_status(&fx, "ho-blk-1"), "open", "blocked is open");
    assert!(
        crate::engine::handoff::open_handoffs(&fx.repo)
            .unwrap()
            .iter()
            .any(|o| o.handoff_id() == "ho-blk-1"),
        "a blocked handoff is still on the open list"
    );
    act(&fx, "progress", "ho-blk-1", WORKER, json!({})).expect("blocked -> in_progress");
    assert_eq!(record(&fx, "ho-blk-1")["status"], "in_progress");
    act(
        &fx,
        "fail",
        "ho-blk-1",
        WORKER,
        json!({"result_summary": "Gave up."}),
    )
    .expect("fail");
    assert_eq!(record(&fx, "ho-blk-1")["status"], "failed");
}

#[test]
fn only_the_addressee_moves_a_handoff_and_the_offerer_cancels_only_while_it_is_open() {
    let fx = fixture();
    handoff(&fx, json!({"handoff_id": "ho-mv-1"})).expect("offer");
    for action in ["accept", "decline", "progress"] {
        for actor in ["claude:lead", "agy:intruder"] {
            let err = act(&fx, action, "ho-mv-1", actor, json!({})).unwrap_err();
            assert!(err.contains("addressee"), "{action} as {actor}: {err}");
        }
    }
    assert_eq!(
        record(&fx, "ho-mv-1")["status"],
        "offered",
        "refusals change nothing"
    );
    act(&fx, "decline", "ho-mv-1", WORKER, json!({})).expect("the addressee declines");
    assert_eq!(record(&fx, "ho-mv-1")["status"], "declined");
    assert_eq!(thread_status(&fx, "ho-mv-1"), "withdrawn");

    handoff(&fx, json!({"handoff_id": "ho-mv-2"})).expect("offer");
    let head = git(&fx, &["rev-parse", "HEAD"]);
    act(
        &fx,
        "complete",
        "ho-mv-2",
        WORKER,
        json!({"head_commit": head, "result_summary": "Nothing to change.",
               "evidence": ["reviewed, no change needed"]}),
    )
    .expect("evidence-backed no-op");
    let late = act(&fx, "cancel", "ho-mv-2", "claude:lead", json!({})).unwrap_err();
    assert!(late.contains("open"), "{late}");
    assert_eq!(record(&fx, "ho-mv-2")["status"], "completed");

    handoff(&fx, json!({"handoff_id": "ho-mv-3"})).expect("offer");
    let other = act(&fx, "cancel", "ho-mv-3", "agy:intruder", json!({})).unwrap_err();
    assert!(other.contains("addressed"), "{other}");
    let cancelled = act(&fx, "cancel", "ho-mv-3", "claude:lead", json!({})).expect("cancel");
    assert_eq!(cancelled["to_peer"], WORKER, "{cancelled}");
    assert_eq!(record(&fx, "ho-mv-3")["status"], "cancelled");
}

#[test]
fn the_result_tool_and_the_closing_actions_are_one_verification_and_one_record_update() {
    let fx = fixture();
    let base = git(&fx, &["rev-parse", "HEAD"]);
    std::fs::write(fx.dir.path().join("tracked.txt"), "one\nwip\n").unwrap();
    handoff(
        &fx,
        json!({"handoff_id": "ho-eq-a", "include_uncommitted": true}),
    )
    .expect("a");
    handoff(
        &fx,
        json!({"handoff_id": "ho-eq-b", "include_uncommitted": true}),
    )
    .expect("b");
    let via_tool = result(&fx, "ho-eq-a", "done", Some(&base)).unwrap_err();
    let via_action = act(
        &fx,
        "complete",
        "ho-eq-b",
        WORKER,
        json!({"head_commit": base, "result_summary": "Worked on it.", "evidence": ["cargo test"]}),
    )
    .unwrap_err();
    assert!(via_tool.contains("commits_ahead"), "{via_tool}");
    assert_eq!(via_tool, via_action, "the same refusal, from the same code");
    assert_eq!(record(&fx, "ho-eq-a")["status"], "offered");
    assert_eq!(record(&fx, "ho-eq-b")["status"], "offered");

    // A failure reported by either entry point lands on the record the same way.
    result(&fx, "ho-eq-a", "failed", None).expect("tool fail");
    act(
        &fx,
        "fail",
        "ho-eq-b",
        WORKER,
        json!({"result_summary": "Worked on it."}),
    )
    .expect("action fail");
    assert_eq!(record(&fx, "ho-eq-a")["status"], "failed");
    assert_eq!(record(&fx, "ho-eq-b")["status"], "failed");
}

/// A peer goes by its id, its callsign and, while nobody else has it, its role: every step takes
/// any of them, and the record keeps the id.
#[test]
fn every_step_of_a_handoff_takes_the_names_a_peer_goes_by() {
    let fx = fixture();
    let peers = handle_tool_call("waylode_agent_peers", &json!({"repo_path": fx.repo})).unwrap();
    let callsign = peers["peers"][0]["callsign"].as_str().unwrap().to_string();
    let offered = handoff(
        &fx,
        json!({"handoff_id": "ho-names", "to_peer": callsign, "job_id": "gp-names"}),
    )
    .expect("offer to a callsign");
    assert_eq!(offered["to_peer"], WORKER, "{offered}");
    assert_eq!(record(&fx, "ho-names")["job_id"], "gp-names");

    let taken = act(&fx, "accept", "ho-names", "handoff-worker", json!({})).expect("by role");
    assert_eq!(taken["handoff"]["status"], "accepted", "{taken}");
    act(
        &fx,
        "progress",
        "ho-names",
        &callsign,
        json!({"notes": "half way"}),
    )
    .expect("by callsign");
    let head = commit_child(&fx);
    let done = result_as(&fx, "handoff-worker", "ho-names", "done", Some(&head)).expect("by role");
    assert_eq!(done["verified"], true, "{done}");
    assert_eq!(record(&fx, "ho-names")["status"], "completed");
    assert_eq!(records(&fx, json!({"job_id": "gp-names"})).len(), 1);
    assert!(records(&fx, json!({"job_id": "gp-other"})).is_empty());
}

#[test]
fn the_handoff_tool_requires_only_a_repo_and_names_its_actions() {
    let tool = crate::mcp::tools()
        .into_iter()
        .find(|tool| tool["name"] == "waylode_agent_handoff")
        .expect("advertised");
    assert_eq!(tool["inputSchema"]["required"], json!(["repo_path"]));
    let actions = tool["inputSchema"]["properties"]["action"]["enum"]
        .as_array()
        .expect("action enum");
    for action in [
        "offer", "accept", "decline", "progress", "complete", "fail", "block", "cancel", "list",
    ] {
        assert!(
            actions.iter().any(|a| a == action),
            "{action} missing from {actions:?}"
        );
    }
    assert_eq!(
        crate::mcp::tools()
            .iter()
            .filter(|t| t["name"] == "waylode_agent_handoff")
            .count(),
        1,
        "one tool under that name"
    );
    let fx = fixture();
    let err = act(&fx, "explode", "ho-x", "claude:lead", json!({})).unwrap_err();
    assert!(err.contains("action"), "{err}");
    let missing = handle_tool_call(
        "waylode_agent_handoff",
        &json!({"repo_path": fx.repo, "action": "offer", "from_peer": "claude:lead"}),
    )
    .unwrap_err();
    assert!(
        missing.contains("to_peer") || missing.contains("title"),
        "{missing}"
    );
    let no_id = handle_tool_call(
        "waylode_agent_handoff",
        &json!({"repo_path": fx.repo, "action": "accept"}),
    )
    .unwrap_err();
    assert!(no_id.contains("handoff_id"), "{no_id}");
}

#[test]
fn a_caller_bound_to_one_session_cannot_offer_or_move_a_handoff_as_another_peer() {
    let fx = fixture();
    // Each session is its own process: WORKER (session 1111...) and an unrelated agent (9999...).
    let worker_process = StandInProcess::spawn();
    let other_process = StandInProcess::spawn();
    for (provider, sid, role, pid) in [
        (
            "agy",
            "11111111-2222-4333-8444-666666666666",
            "handoff-worker",
            worker_process.pid(),
        ),
        (
            "claude",
            "99999999-9999-4999-8999-999999999999",
            "handoff-other",
            other_process.pid(),
        ),
    ] {
        handle_tool_call(
            "waylode_agent_register",
            &json!({
                "repo_path": fx.repo, "provider": provider, "surface": "terminal",
                "provider_session_id": sid, "role": role, "pid": pid,
            }),
        )
        .expect("register a session's process");
    }
    // A handoff already offered to WORKER, made before any caller is bound.
    handoff(&fx, json!({"handoff_id": "ho-spoof-1"})).expect("offer");
    {
        let serial = crate::test_support::env::env_serial();
        let _env = crate::test_support::env::bind_env(&serial)
            .remove("WAYLODE_SESSION_ID")
            .remove("GITPULSE_SESSION_ID")
            .remove("WAYLODE_TERMINAL_SESSION")
            .remove("GITPULSE_TERMINAL_SESSION");
        let _ancestor = TestAncestor::bind(other_process.pid());
        // The caller is session 9999...: it is not WORKER, so it cannot accept as WORKER ...
        let accept = act(&fx, "accept", "ho-spoof-1", WORKER, json!({})).unwrap_err();
        assert!(accept.contains("sender_spoof_refused"), "{accept}");
        // ... nor report a result as WORKER, nor offer as WORKER.
        let result = act(
            &fx,
            "block",
            "ho-spoof-1",
            WORKER,
            json!({"result_summary": "pretending"}),
        )
        .unwrap_err();
        assert!(result.contains("sender_spoof_refused"), "{result}");
        let offer = handle_tool_call(
            "waylode_agent_handoff",
            &json!({
                "repo_path": fx.repo, "from_peer": WORKER, "to_peer": "claude:lead",
                "title": "Not mine to offer", "acceptance": ["x"],
            }),
        )
        .unwrap_err();
        assert!(offer.contains("sender_spoof_refused"), "{offer}");
    }
    assert_eq!(
        record(&fx, "ho-spoof-1")["status"],
        "offered",
        "refusals change nothing"
    );
    // The owner itself, whose process is WORKER's, is not refused.
    let serial = crate::test_support::env::env_serial();
    let _env = crate::test_support::env::bind_env(&serial)
        .remove("WAYLODE_SESSION_ID")
        .remove("GITPULSE_SESSION_ID")
        .remove("WAYLODE_TERMINAL_SESSION")
        .remove("GITPULSE_TERMINAL_SESSION");
    let _ancestor = TestAncestor::bind(worker_process.pid());
    act(&fx, "accept", "ho-spoof-1", WORKER, json!({})).expect("the owner accepts");
    assert_eq!(record(&fx, "ho-spoof-1")["status"], "accepted");
}

#[cfg(unix)]
mod judged {
    //! The command that keeps a handoff's uncommitted work, as it is judged.

    use super::*;
    use crate::harness::host_route::{
        app_route_for_tests,
        tests::sent::{recorder, requests, HOST_ACTION, NOT_AN_AGENTS as REFUSED},
    };
    use crate::harness::sidecar::{bind_test_binary, test_serial};
    use crate::harness::HostRoute;
    use crate::mcp::handoff_tools::{record_offer, OfferParams};

    fn offer(fx: &Fixture, id: &str, route: HostRoute) -> OfferParams {
        OfferParams {
            repo_path: fx.repo.clone(),
            origin: MessageOrigin::Person,
            from_peer: "claude:lead".into(),
            to_peer: "handoff-worker".into(),
            title: "Finish the parser".into(),
            summary: None,
            acceptance: vec!["parser tests pass".into()],
            files: Vec::new(),
            symbols: Vec::new(),
            steps: Vec::new(),
            notes: None,
            verification_commands: Vec::new(),
            include_uncommitted: true,
            force_ignored: false,
            job_id: None,
            task_id: None,
            branch: None,
            worktree_path: None,
            base_commit: None,
            handoff_id: Some(id.into()),
            transfer_claims: false,
            include_change_brief: false,
            authority: None,
            statements: Vec::new(),
            route,
        }
    }

    /// The words sent for `id`, or `None` when the request carried none.
    fn sent_for(harness: &std::path::Path, id: &str) -> Option<Vec<String>> {
        let reference = format!("refs/waylode/handoffs/{id}");
        let mine: Vec<Value> = requests(harness)
            .into_iter()
            .filter(|r| {
                r["command"]
                    .as_str()
                    .is_some_and(|c| c.contains(&reference))
            })
            .collect();
        assert_eq!(mine.len(), 1, "judged once: {mine:?}");
        mine[0].get("host_argv").map(|words| {
            let words = words.as_array().unwrap();
            words.iter().map(|w| w.as_str().unwrap().into()).collect()
        })
    }

    #[test]
    fn both_callers_mark_the_command_that_git_runs() {
        let serial = test_serial();
        let fx = fixture();
        let harness = tempfile::tempdir().unwrap();
        let _binary = bind_test_binary(&serial, recorder(harness.path(), HOST_ACTION));
        std::fs::write(fx.dir.path().join("tracked.txt"), "one\ntwo\n").unwrap();

        let made = |id: &str| {
            let reference = format!("refs/waylode/handoffs/{id}");
            let commit = git(&fx, &["rev-parse", &reference]);
            let absent = "0".repeat(commit.len());
            ["git", "update-ref", &reference, &commit, &absent].map(String::from)
        };
        handoff(
            &fx,
            json!({"include_uncommitted": true, "handoff_id": "ho-tool"}),
        )
        .expect("the tool");
        assert_eq!(
            sent_for(harness.path(), "ho-tool").unwrap(),
            made("ho-tool")
        );

        assert!(record_offer(&offer(&fx, "ho-app", app_route_for_tests())).is_ok());
        let words = sent_for(harness.path(), "ho-app");
        if cfg!(feature = "gui") {
            assert_eq!(words.unwrap(), made("ho-app"));
        }

        assert!(record_offer(&offer(&fx, "ho-plain", HostRoute::Unmarked)).is_ok());
        assert_eq!(sent_for(harness.path(), "ho-plain"), None);
        handoff(
            &fx,
            json!({"include_uncommitted": true, "force_ignored": true, "handoff_id": "ho-forced"}),
        )
        .expect("this harness allows everything");
        assert_eq!(sent_for(harness.path(), "ho-forced"), None);
    }

    #[test]
    fn a_refusal_keeps_no_reference_and_offers_nothing() {
        let serial = test_serial();
        let fx = fixture();
        let harness = tempfile::tempdir().unwrap();
        let _binary = bind_test_binary(&serial, recorder(harness.path(), REFUSED));
        std::fs::write(fx.dir.path().join("tracked.txt"), "one\ntwo\n").unwrap();
        let before = git(&fx, &["status", "--porcelain"]);
        let refused = handoff(
            &fx,
            json!({"include_uncommitted": true, "handoff_id": "ho-no"}),
        );
        assert!(refused.unwrap_err().contains("Blocked"));
        assert!(record_offer(&offer(&fx, "ho-no-2", app_route_for_tests())).is_err());
        assert_eq!(git(&fx, &["for-each-ref", "refs/waylode/handoffs/"]), "");
        assert_eq!(git(&fx, &["status", "--porcelain"]), before);
    }
}
