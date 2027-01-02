// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The tools of causal tracing, waiting and statements through the tool dispatcher.

use super::super::a2a::TestAncestor;
use super::super::a2a_identity_tests::Agent;
use super::super::a2a_tests::trusted_git_repo;
use super::super::handle_tool_call;
use super::*;
use crate::ledger::{self, Draft, EventStamp};
use crate::test_support::{env, refusal_code};
use crate::trace::analyze::Category;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

const WORKER_SID: &str = "aaaaaaaa-7007-4007-8007-000000000001";
const JUDGE_SID: &str = "aaaaaaaa-7007-4007-8007-000000000002";

fn records_a_failed_command(repo: &str) {
    ledger::append(Draft {
        repo_path: repo.into(),
        session_id: Some(WORKER_SID.into()),
        action: "session.command".into(),
        object: Some("cargo test".into()),
        outcome: Some(ledger::Outcome::Failed),
        detail_json: Some(json!({ "result": "error", "tool_use_id": "t1" }).to_string()),
        event_stamp: Some(EventStamp {
            occurred_at: ledger::ids::iso8601_utc(ledger::ids::now_millis()),
            occurred_at_basis: "transcript".into(),
            task_basis: "unbound".into(),
        }),
        ..Draft::default()
    })
    .expect("append");
}

fn ask(tool: &str, args: Value) -> Result<Value, String> {
    handle_tool_call(tool, &args)
}

/// Every path in the repository, its Git folder included.
fn paths(repo: &Path) -> BTreeSet<PathBuf> {
    let mut found = BTreeSet::new();
    let mut folders = vec![repo.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                folders.push(path.clone());
            }
            found.insert(path);
        }
    }
    found
}

/// No session in the environment: only its process shows who a caller is.
macro_rules! no_named_session {
    () => {
        let serial = env::env_serial();
        let _env = env::bind_env(&serial)
            .remove("WAYLODE_SESSION_ID")
            .remove("GITPULSE_SESSION_ID")
            .remove("WAYLODE_TERMINAL_SESSION")
            .remove("GITPULSE_TERMINAL_SESSION");
    };
}

#[test]
fn the_categories_offered_are_the_ones_the_analyzer_has() {
    // A new category has to be added here, and then to the list.
    let name = |category: Category| match category {
        Category::Prompt
        | Category::ToolSchema
        | Category::ToolCall
        | Category::Memory
        | Category::Model
        | Category::Permission
        | Category::Handoff
        | Category::Statement
        | Category::Code
        | Category::Environment => category.as_str(),
    };
    let offered: BTreeSet<&str> = CATEGORIES.iter().copied().collect();
    assert_eq!(offered.len(), 10);
    for text in offered {
        assert_eq!(Category::parse(text).map(name), Some(text));
    }
}

#[test]
fn the_reads_make_no_file_in_a_repository_nobody_worked_in() {
    let (dir, repo) = trusted_git_repo();
    let before = paths(dir.path());
    for tool in [
        "waylode_wait_graph",
        "waylode_statements",
        "waylode_failure_analysis",
        "waylode_watchdog_status",
    ] {
        let answer = ask(tool, json!({ "repo_path": repo })).expect(tool);
        assert_eq!(answer["ok"], true, "{tool}: {answer}");
        let made: Vec<_> = paths(dir.path()).difference(&before).cloned().collect();
        assert!(made.is_empty(), "{tool} made {made:?}");
    }
}

#[test]
fn a_replay_is_recorded_under_the_peer_the_caller_is_and_says_how_that_is_known() {
    no_named_session!();
    let (_dir, repo) = trusted_git_repo();
    let worker = Agent::join(&repo, WORKER_SID, json!({ "role": "builder" }));
    let judge = Agent::join(&repo, JUDGE_SID, json!({ "role": "judge" }));
    records_a_failed_command(&repo);
    let found = worker.call("waylode_failure_analysis", json!({ "repo_path": repo }));
    assert_eq!(found["available"], true, "{found}");
    assert_eq!(found["failure"]["label"], "cargo test", "{found}");
    let failure = found["failure"]["step"].clone();
    let replay = |by: &str, run: &str| {
        json!({
            "repo_path": repo, "recorded_by": by, "failure": failure, "changed": "prompt",
            "passed": true, "run": run,
        })
    };

    // By the role it holds, and recorded under its own id.
    let said = worker.call("waylode_replay_outcome", replay("builder", "one"));
    assert_eq!(said["recorded"]["recorded_by"], worker.peer_id.as_str());
    assert_eq!(said["recorded_by_identity"], "proven");
    assert_eq!(said["trials"][0]["verdict"], "inconclusive");

    // A running agent's name is refused to another one, and nothing is recorded.
    let refused = judge
        .try_call("waylode_replay_outcome", replay(&worker.peer_id, "two"))
        .expect_err("another agent's name");
    assert_eq!(refusal_code(&refused), "sender_spoof_refused", "{refused}");

    // Nobody can be seen behind this call, so its name is only what it says.
    let _nobody = TestAncestor::none();
    let said = ask("waylode_replay_outcome", replay("a-person", "three")).expect("recorded");
    assert_eq!(said["recorded"]["recorded_by"], "a-person");
    assert_eq!(said["recorded_by_identity"], "self-asserted");
    let answer = ask("waylode_failure_analysis", json!({ "repo_path": repo })).expect("answer");
    assert_eq!(answer["trials"][0]["change"]["runs"], 2, "{answer}");
}

#[test]
fn two_selectors_or_a_step_without_its_campaign_are_refused() {
    let (_dir, repo) = trusted_git_repo();
    for args in [
        json!({ "repo_path": repo, "session_id": "a", "handoff_id": "b" }),
        json!({ "repo_path": repo, "node_id": "a" }),
        json!({ "repo_path": repo, "subagent_id": "a" }),
    ] {
        assert!(
            ask("waylode_failure_analysis", args.clone()).is_err(),
            "{args}"
        );
    }
}

/// An open handoff both ways is a circle nobody is parked in.
#[test]
fn open_handoffs_that_wait_for_each_other_are_a_potential_cycle() {
    no_named_session!();
    let (_dir, repo) = trusted_git_repo();
    let one = Agent::join(&repo, WORKER_SID, json!({ "role": "builder" }));
    let two = Agent::join(&repo, JUDGE_SID, json!({ "role": "judge" }));
    for (from, to, id) in [(&one, &two, "ho-there"), (&two, &one, "ho-back")] {
        from.call(
            "waylode_agent_handoff",
            json!({
                "repo_path": repo, "from_peer": from.peer_id, "to_peer": to.peer_id,
                "title": "t", "acceptance": ["a"], "handoff_id": id,
            }),
        );
    }
    let graph = one.call("waylode_wait_graph", json!({ "repo_path": repo }));
    assert_eq!(graph["totals"]["potential"], 1, "{graph}");
    assert_eq!(graph["deadlocks"], json!([]), "{graph}");
    assert!(graph["potential"][0]["why_not_deadlock"].is_string());
}
