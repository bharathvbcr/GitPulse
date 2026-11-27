//! End-to-end tests of `waylode_agent_handoff` and `waylode_agent_result` through the tool dispatcher.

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

#[test]
fn force_ignored_shares_an_ignored_file_but_never_a_secret_like_one() {
    let fx = fixture();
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
