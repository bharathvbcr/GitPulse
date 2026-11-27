//! End-to-end tests of `waylode_agent_handoff` and `waylode_agent_result` through the tool dispatcher.

use super::handle_tool_call;
use crate::engine::agent_bus::{post_thread_message, MessageOrigin};
use crate::engine::git_cli::git_text;
use crate::test_support::git_in;
use serde_json::{json, Value};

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
    let mut args = json!({
        "repo_path": fx.repo,
        "from_peer": "agy:handoff-worker",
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
        Some("handoff-worker"),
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
