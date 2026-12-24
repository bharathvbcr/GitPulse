// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `waylode_turn_checkpoints` as an agent meets it: advertised read-only, its
//! answers match the declared schema, a list and a patch reach the wire, and
//! a read that could not run says so instead of answering with an empty list.

use super::*;
use crate::engine::turn_checkpoint as tc;
use crate::test_support::{git_in, git_repo, write};

fn schema() -> Value {
    tools()
        .into_iter()
        .find(|t| t["name"] == "waylode_turn_checkpoints")
        .expect("advertised")["outputSchema"]
        .clone()
}

fn conforms(payload: &Value) {
    let violations: Vec<String> = validate::validate(payload, &schema())
        .iter()
        .map(validate::Violation::render)
        .collect();
    assert!(violations.is_empty(), "{violations:?}\n{payload}");
}

fn take(path: &str, now_ms: u64) -> tc::CaptureResult {
    let index = tempfile::tempdir().unwrap();
    let cfg = tc::CaptureConfig {
        now_ms,
        index_dir: Some(index.path().to_path_buf()),
        ..tc::CaptureConfig::production()
    };
    tc::capture_turn_checkpoint(
        path,
        &tc::CaptureRequest {
            event: tc::TurnEvent::TurnEnd,
            session_id: Some("s1"),
            label: Some("done"),
        },
        &cfg,
    )
}

#[test]
fn it_is_advertised_read_only() {
    let tool = tools()
        .into_iter()
        .find(|t| t["name"] == "waylode_turn_checkpoints")
        .expect("advertised");
    assert_eq!(tool["annotations"]["readOnlyHint"], true);
    assert_eq!(tool["annotations"]["destructiveHint"], false);
    assert_eq!(tool["inputSchema"]["required"], json!(["repo_path"]));
}

#[test]
fn a_list_and_a_patch_reach_the_wire() {
    let repo = git_repo();
    let path = repo.path().to_str().unwrap().to_string();
    write(repo.path(), "seed.txt", "seed\n");
    git_in(repo.path(), &["add", "seed.txt"]);
    git_in(repo.path(), &["commit", "-q", "-m", "seed"]);
    write(repo.path(), "notes.txt", "hello\n");
    let first = take(&path, 50_000_000);
    assert_eq!(first.outcome, tc::CaptureOutcome::Captured, "{first:?}");

    let listed =
        handle_tool_call("waylode_turn_checkpoints", &json!({ "repo_path": path })).expect("call");
    conforms(&listed);
    assert_eq!(listed["ok"], true, "{listed}");
    assert_eq!(listed["total"], 1);
    assert_eq!(listed["truncated"], false);
    let entry = &listed["checkpoints"][0];
    assert_eq!(entry["event"], "turn_end");
    assert_eq!(entry["label"], "done");
    assert_eq!(entry["session_id"], "s1");
    assert!(entry["omissions"]["untracked_admitted"].as_u64().unwrap() >= 1);

    let id = entry["id"].as_str().unwrap();
    let patch = handle_tool_call(
        "waylode_turn_checkpoints",
        &json!({ "repo_path": path, "id": id }),
    )
    .expect("call");
    conforms(&patch);
    assert_eq!(patch["ok"], true, "{patch}");
    assert!(patch["diff"]["patch"].as_str().unwrap().contains("+hello"));
    assert_eq!(patch["diff"]["truncated"], false);

    let limited = handle_tool_call(
        "waylode_turn_checkpoints",
        &json!({ "repo_path": path, "limit": 1 }),
    )
    .expect("call");
    assert_eq!(limited["checkpoints"].as_array().unwrap().len(), 1);
}

#[test]
fn a_read_that_could_not_run_is_not_an_empty_list() {
    let repo = git_repo();
    let path = repo.path().to_str().unwrap().to_string();
    let unknown = handle_tool_call(
        "waylode_turn_checkpoints",
        &json!({ "repo_path": path, "id": "123" }),
    )
    .expect("call");
    conforms(&unknown);
    assert_eq!(unknown["ok"], false, "{unknown}");
    assert!(!unknown["error"].as_str().unwrap().is_empty());

    let orphan = handle_tool_call(
        "waylode_turn_checkpoints",
        &json!({ "repo_path": path, "against": "123" }),
    )
    .expect("call");
    assert_eq!(orphan["ok"], false);

    let dir = tempfile::tempdir().unwrap();
    let not_a_repo = handle_tool_call(
        "waylode_turn_checkpoints",
        &json!({ "repo_path": dir.path().to_str().unwrap() }),
    )
    .expect("call");
    conforms(&not_a_repo);
    assert_eq!(not_a_repo["ok"], false);

    let empty =
        handle_tool_call("waylode_turn_checkpoints", &json!({ "repo_path": path })).expect("call");
    assert_eq!(empty["ok"], true);
    assert_eq!(empty["total"], 0);
}

#[test]
fn the_arguments_are_bounded_at_the_wire() {
    let repo = git_repo();
    let path = repo.path().to_str().unwrap();
    for bad in [
        json!({ "repo_path": path, "limit": 51 }),
        json!({ "repo_path": path, "limit": 0 }),
        json!({ "repo_path": path, "id": "1".repeat(21) }),
        json!({ "repo_path": path, "unknown": true }),
    ] {
        assert!(
            validate_arguments("waylode_turn_checkpoints", &bad).is_err(),
            "{bad}"
        );
    }
}

/// A restore that cannot happen is refused before anything is judged, so the
/// harness never allows, and the ledger never records, a restore over unsaved
/// work.
#[cfg(unix)]
#[test]
fn a_restore_is_checked_before_it_is_judged() {
    use crate::harness::host_route::tests::sent::{recorder, requests, HOST_ACTION};
    let serial = crate::harness::sidecar::test_serial();
    let harness = tempfile::tempdir().unwrap();
    let binary =
        crate::harness::sidecar::bind_test_binary(&serial, recorder(harness.path(), HOST_ACTION));
    let repo = git_repo();
    let path = repo.path().to_str().unwrap().to_string();
    crate::test_support::trust_repo(repo.path());
    write(repo.path(), "seed.txt", "seed\n");
    git_in(repo.path(), &["add", "seed.txt"]);
    git_in(repo.path(), &["commit", "-q", "-m", "seed"]);
    write(repo.path(), "seed.txt", "checkpoint\n");
    let taken = take(&path, 50_000_000);
    assert_eq!(taken.outcome, tc::CaptureOutcome::Captured, "{taken:?}");
    let listed =
        handle_tool_call("waylode_turn_checkpoints", &json!({ "repo_path": path })).expect("list");
    let checkpoint = listed["checkpoints"][0]["ref_name"]
        .as_str()
        .expect("ref")
        .to_string();
    write(repo.path(), "seed.txt", "unsaved\n");

    let restore = |args: Value| {
        let mut call = json!({ "repo_path": path });
        call.as_object_mut()
            .unwrap()
            .extend(args.as_object().unwrap().clone());
        handle_tool_call("waylode_checkpoint_restore", &call)
    };
    for refused in [
        json!({ "checkpoint_ref": checkpoint }),
        json!({ "checkpoint_ref": "refs/gitpulse/turns/none/1" }),
        json!({ "checkpoint_ref": "refs/heads/main" }),
        json!({ "checkpoint_ref": checkpoint, "worktree_path": harness.path() }),
    ] {
        let answer = restore(refused.clone());
        assert!(answer.is_err(), "{refused}: {answer:?}");
        assert!(requests(harness.path()).is_empty(), "{refused} was judged");
    }
    assert_eq!(
        std::fs::read_to_string(repo.path().join("seed.txt")).unwrap(),
        "unsaved\n"
    );

    // Forced, it reaches the gate as anybody's command would: without Waylode's
    // words, so the real harness refuses it.
    drop(binary);
    let refusing = tempfile::tempdir().unwrap();
    {
        let _refusing = crate::harness::sidecar::bind_test_binary(
            &serial,
            recorder(
                refusing.path(),
                r#"{"action":"deny","rule":"command.git_read_argument","severity":"hard","reason":"no","target":"","task_id":"","demoted":""}"#,
            ),
        );
        let answer = restore(json!({ "checkpoint_ref": checkpoint, "force": true }));
        let said = answer.expect_err("forcing is a person's to do");
        assert!(
            said.contains(crate::harness::host_route::FORCE_IN_APP),
            "{said}"
        );
    }
    let forced = requests(refusing.path());
    assert_eq!(forced.len(), 1, "{forced:?}");
    assert!(forced[0].get("host_argv").is_none(), "{forced:?}");
    assert_eq!(
        std::fs::read_to_string(repo.path().join("seed.txt")).unwrap(),
        "unsaved\n"
    );
    let _binary = crate::harness::sidecar::bind_test_binary(
        &serial,
        harness.path().join("manvi").to_string_lossy(),
    );

    git_in(repo.path(), &["checkout", "-q", "--", "seed.txt"]);
    restore(json!({ "checkpoint_ref": checkpoint })).expect("a clean tree is restored");
    let judged = requests(harness.path());
    assert_eq!(judged.len(), 1, "{judged:?}");
    assert_eq!(
        judged[0]["host_argv"],
        json!(["git", "read-tree", "--reset", "-u", checkpoint])
    );
    assert_eq!(
        std::fs::read_to_string(repo.path().join("seed.txt")).unwrap(),
        "checkpoint\n"
    );
}
