// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Spec 004 [T-36]: an agent's kickoff cannot choose where its worker runs.
//!
//! Running on a remote host is a person's decision made on the Mac (an
//! approved host, a native confirm), never an argument an agent passes. So
//! neither `waylode_kickoff_agent` nor the desktop kickoff spawn it relays to
//! may advertise a host or placement field, and both refuse one outright
//! rather than ignoring it.

use super::validate::ToolArgs;
use super::*;
use serde_json::json;

/// Words a field that chose a machine would carry in its name.
const PLACEMENT_WORDS: &[&str] = &[
    "host",
    "placement",
    "remote",
    "ssh",
    "runner",
    "where",
    "machine",
    "node",
    "location",
    "runs_on",
    "destination",
];

fn names_a_place(field: &str) -> bool {
    let field = field.to_ascii_lowercase();
    PLACEMENT_WORDS.iter().any(|word| field.contains(word))
}

fn minimal_kickoff() -> serde_json::Map<String, Value> {
    json!({
        "repo_path": "/tmp/repo",
        "from_agent": "claude:coordinator",
        "to_agent": "claude:worker",
        "task_id": "ft-0000",
    })
    .as_object()
    .unwrap()
    .clone()
}

#[test]
fn kickoff_carries_no_placement() {
    // What the tool advertises to agents.
    let tool = catalog()
        .iter()
        .find(|tool| tool["name"] == "waylode_kickoff_agent")
        .expect("waylode_kickoff_agent is in the catalog");
    let schema = &tool["inputSchema"];
    let advertised: Vec<&str> = schema["properties"]
        .as_object()
        .expect("kickoff schema has properties")
        .keys()
        .map(String::as_str)
        .collect();
    assert!(advertised.len() >= 4, "{advertised:?}");
    let placed: Vec<&str> = advertised
        .iter()
        .copied()
        .filter(|f| names_a_place(f))
        .collect();
    assert!(
        placed.is_empty(),
        "kickoff advertises placement fields: {placed:?}"
    );
    assert_eq!(
        schema["additionalProperties"],
        json!(false),
        "kickoff must refuse fields it does not declare"
    );

    // What its handler parses: the same fields, nothing else.
    let parsed: Vec<&str> = <KickoffAgentArgs as ToolArgs>::FIELDS.to_vec();
    assert!(parsed.iter().all(|f| !names_a_place(f)), "{parsed:?}");

    // And a placement field sent anyway is refused, not ignored.
    assert!(<KickoffAgentArgs as ToolArgs>::from_args(&Value::Object(minimal_kickoff())).is_ok());
    for field in [
        "host",
        "placement",
        "remote_host",
        "ssh_host",
        "runner_id",
        "where",
    ] {
        let mut args = minimal_kickoff();
        args.insert(field.to_owned(), json!("build-box"));
        assert!(
            <KickoffAgentArgs as ToolArgs>::from_args(&Value::Object(args)).is_err(),
            "kickoff accepted {field}"
        );
    }
}

/// The desktop side: the kickoff spawn reaches the app as an `agent_deliver`
/// instance request, which names a repository checkout and never a machine.
#[cfg(target_os = "macos")]
#[test]
fn kickoff_carries_no_placement_on_the_desktop_spawn() {
    use crate::desktop::instance::Request;
    let base = json!({
        "kind": "agent_deliver",
        "id": "1",
        "repo": "/tmp/repo",
        "peer_id": "kickoff:edit",
        "msg_id": "kickoff-1",
        "spawn": "terminal",
        "provider": "claude",
        "branch": "feat/ft-0000",
        "prompt": "do the task",
        "task_id": "ft-0000",
    });
    let request: Request = serde_json::from_value(base.clone()).expect("a kickoff spawn parses");
    let echoed = serde_json::to_value(&request).expect("serializes");
    let fields: Vec<&str> = echoed
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert!(fields.iter().all(|f| !names_a_place(f)), "{fields:?}");
    for field in [
        "host",
        "placement",
        "remote_host",
        "ssh_host",
        "runner_id",
        "where",
    ] {
        let mut sent = base.clone();
        sent[field] = json!("build-box");
        assert!(
            serde_json::from_value::<Request>(sent).is_err(),
            "the desktop kickoff spawn accepted {field}"
        );
    }
}
