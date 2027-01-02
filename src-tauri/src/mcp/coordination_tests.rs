// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! MCP-7 and MCP-8: what `waylode_insights` says about the agents at work
//! here, that a part it could not read never looks empty, and that the `peers`
//! resource says how completely it was made.

use super::super::a2a_identity_tests::Agent;
use super::super::a2a_tests::trusted_git_repo;
use super::super::{handle_tool_call, resources};
use super::*;
use crate::insights::live_sessions::KindObservation;
use crate::insights::LiveSession;
use crate::test_support::{git_in, git_stdout};

#[test]
fn the_insights_document_says_who_is_at_work_and_what_waits_for_the_caller() {
    let (_dir, repo) = trusted_git_repo();
    let lead = Agent::join(
        &repo,
        "c0040000-0000-4000-8000-000000000001",
        json!({"role": "lead", "callsign": "amber-fox", "job_id": "gp-7"}),
    );
    let helper = Agent::join(
        &repo,
        "c0040000-0000-4000-8000-000000000002",
        json!({"role": "builder", "job_id": "gp-7"}),
    );
    lead.call(
        "waylode_agent_handoff",
        json!({"repo_path": repo, "action": "offer", "handoff_id": "ho-insight",
               "from_peer": lead.peer_id, "to_peer": helper.peer_id,
               "title": "Tidy", "acceptance": ["it is tidy"], "job_id": "gp-7"}),
    );
    git_in(
        std::path::Path::new(&repo),
        &["remote", "add", "origin", "/nowhere"],
    );
    let read = |who: &Agent| who.call("waylode_insights", json!({"repo_path": repo}));

    let document = read(&helper);
    let section = &document["coordination"];
    assert_eq!(section["ok"], true, "{section}");
    assert_eq!(section["error"], "");
    assert_eq!(section["peers"]["live"], 2, "{section}");
    assert_eq!(section["jobs"]["total"], 1, "{section}");
    let jobs = &section["jobs"]["items"][0];
    assert_eq!(jobs["job_id"], "gp-7", "{section}");
    assert_eq!(jobs["peers"].as_array().unwrap().len(), 2, "{section}");
    assert_eq!(jobs["open_handoffs"], 1, "{section}");
    assert_eq!(section["open_handoffs"]["total"], 1);
    assert_eq!(
        section["open_handoffs"]["items"][0]["handoff_id"], "ho-insight",
        "{section}"
    );
    assert_eq!(section["unread"]["for_peer"], helper.peer_id.as_str());
    assert_eq!(section["unread"]["known_by"], "process");
    assert_eq!(section["unread"]["messages"], 1, "{section}");
    assert_eq!(section["remote_peers"]["total"], 0);
    assert_eq!(read(&lead)["coordination"]["unread"]["messages"], 0);
    assert_eq!(document["remote_branches"]["ok"], true, "{document}");

    // Looking did not read the mail; reading it does.
    helper.call(
        "waylode_agent_inbox",
        json!({"repo_path": repo, "for_peer": helper.peer_id, "ack": true}),
    );
    assert_eq!(read(&helper)["coordination"]["unread"]["messages"], 0);
}

#[test]
fn a_caller_that_is_no_peer_is_told_so_and_not_that_it_has_no_mail() {
    let (_dir, repo) = trusted_git_repo();
    let document = handle_tool_call("waylode_insights", &json!({"repo_path": repo})).unwrap();
    let section = &document["coordination"];
    assert_eq!(section["ok"], true, "{section}");
    assert!(section["unread"].is_null(), "{section}");
    assert!(
        section["unread_note"]
            .as_str()
            .unwrap()
            .contains("waylode_agent_register"),
        "{section}"
    );
}

/// The sessions are the ones the snapshot's own scan saw: nothing on this
/// machine is a session called this, so a second scan could not list it.
#[test]
fn the_section_stands_on_the_snapshots_own_scan() {
    let (_dir, repo) = trusted_git_repo();
    let repo = std::fs::canonicalize(&repo).unwrap();
    let mut snapshot = crate::insights::snapshot(repo.to_str().unwrap());
    assert!(snapshot.observation.is_some(), "the scan is handed on");
    let session: LiveSession = serde_json::from_value(json!({
        "kind": "claude", "pid": std::process::id(), "entrypoint": "cli",
        "status": "busy", "cwd": repo, "session_id": "c0040000-0000-4000-8000-0000000000aa",
    }))
    .unwrap();
    snapshot.observation = Some(vec![KindObservation {
        kind: "claude".into(),
        ok: true,
        live: vec![session],
        ..KindObservation::default()
    }]);

    let document = beside(json!(snapshot), &snapshot, Instant::now());

    let section = &document["coordination"];
    assert_eq!(section["peers"]["live"], 1, "{section}");
    assert!(
        section["peers"]["items"][0]["peer_id"]
            .as_str()
            .unwrap()
            .contains("0000000000aa"),
        "{section}"
    );
    assert!(document["stages_ms"]["coordination"].is_u64());
}

/// Without every checkout, a branch pushed from the one that is missing would
/// be listed as another clone's.
#[test]
fn branches_are_not_judged_by_a_listing_that_failed() {
    let (_dir, repo) = trusted_git_repo();
    let failed = Err(CommandError::from("git worktree list was refused"));
    let found = remote_section(&repo, failed, Duration::from_secs(5));
    assert!(!found.ok, "{found:?}");
    assert!(found.error.contains("was refused"), "{found:?}");

    // A listing the snapshot cut is made again, for both sections at once.
    let mut snapshot = crate::insights::snapshot(&repo);
    let whole = snapshot.worktrees.items.len();
    snapshot.worktrees.items.clear();
    snapshot.worktrees.truncated = true;
    assert_eq!(
        listed_worktrees(&snapshot.worktrees, &repo).unwrap().len(),
        whole
    );
}

#[test]
fn jobs_past_the_room_are_counted() {
    let peers: Vec<ReconciledPeer> = (0..MAX_ROWS + 5)
        .map(|n| {
            serde_json::from_value(json!({
                "peer_id": format!("claude:{n}"), "provider": "claude", "surface": "terminal",
                "worktree_path": "/r", "turn_state": "running", "updated_at_ms": 1,
                "job_id": format!("gp-{n:02}"), "liveness": "live",
            }))
            .unwrap()
        })
        .collect();
    let found = jobs(&peers, &[]);
    assert_eq!(found["total"], MAX_ROWS + 5);
    assert_eq!(found["items"].as_array().unwrap().len(), MAX_ROWS);
}

/// A handoff recorded before handoffs named a job belongs to its task's, as it does in
/// `waylode_agent_handoff list`.
#[test]
fn a_handoff_that_names_only_a_task_counts_for_the_tasks_job() {
    let mut handoff: agent_bus::AgentWorkHandoff = serde_json::from_value(json!({
        "handoff_id": "h-1", "title": "t", "summary": "s", "from_peer": "a", "to_peer": "b",
        "status": "offered", "created_at_ms": 1, "updated_at_ms": 1, "task_id": "T-7",
        "thread_key": "handoff-h-1", "seq": 1,
    }))
    .unwrap();
    let job = agent_bus::job_id_for_task("T-7").unwrap();
    let found = jobs(&[], std::slice::from_ref(&handoff));
    assert_eq!(found["total"], 1, "{found}");
    assert_eq!(found["items"][0]["job_id"], job.as_str(), "{found}");
    assert_eq!(handoff_row(&handoff)["job_id"], job.as_str());
    handoff.job_id = Some("gp-7".into());
    assert_eq!(handoff_row(&handoff)["job_id"], "gp-7");
}

/// What Claude Code says a session is doing goes before what its record last said: nothing writes
/// the record when a turn is interrupted.
#[test]
fn a_peer_is_shown_doing_what_it_was_seen_doing() {
    let mut peer: ReconciledPeer = serde_json::from_value(json!({
        "peer_id": "claude:1", "provider": "claude", "surface": "terminal",
        "worktree_path": "/r", "turn_state": "running", "updated_at_ms": 1, "liveness": "live",
    }))
    .unwrap();
    assert_eq!(peer_row(&peer)["turn_state"], "running");
    peer.seen = Some(agent_bus::SeenSession::default());
    assert_eq!(peer_row(&peer)["turn_state"], "running");
    peer.seen = Some(agent_bus::SeenSession {
        turn_state: Some("idle"),
        ..Default::default()
    });
    assert_eq!(peer_row(&peer)["turn_state"], "idle");
}

/// The section reads the bus several times. A writer that holds it must not make each read wait
/// as long as a write may.
#[test]
fn a_bus_that_stays_locked_does_not_hold_the_answer_past_its_deadline() {
    let (_dir, repo) = trusted_git_repo();
    let _peer = Agent::join(&repo, "c0040000-0000-4000-8000-0000000000bb", json!({}));
    let snapshot = crate::insights::snapshot(&repo);
    let lock = Path::new(&repo).join(".git/gitpulse/lanes/.bus.lock");
    assert!(lock.exists(), "the bus's own lock file");
    let held = agent_bus::exclusive_file_lock(&lock, Duration::from_secs(5), "test").unwrap();

    let began = Instant::now();
    let within = Duration::from_millis(1500);
    let document = beside_within(json!(snapshot), &snapshot, began, within);
    let took = began.elapsed();
    drop(held);

    assert!(took < Duration::from_secs(8), "{took:?}");
    let section = &document["coordination"];
    assert_eq!(section["ok"], false);
    assert_ne!(section["error"], "");
}

#[test]
fn past_the_snapshots_deadline_both_sections_say_they_were_not_read() {
    let (_dir, repo) = trusted_git_repo();
    let snapshot = crate::insights::snapshot(&repo);
    let document = beside_within(json!(snapshot), &snapshot, Instant::now(), Duration::ZERO);
    for name in ["coordination", "remote_branches"] {
        let section = &document[name];
        assert_eq!(section["ok"], false, "{section}");
        assert!(
            section["error"]
                .as_str()
                .unwrap()
                .contains("used all its time"),
            "{section}"
        );
    }
    assert!(document["coordination"]["peers"].is_null());
    assert_eq!(document["worktrees"]["ok"], true, "the rest stands");
}

/// A plain clone nobody approved is read as far as Git goes. Its section must
/// neither fail for that nor claim there is no mail. Only Unix can tell that a
/// repository is inert (`repository_trust::inert`), so elsewhere the section is
/// refused, and no part of it reads as empty.
#[test]
fn a_repository_nobody_approved_is_answered_without_its_mail() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().to_str().unwrap();
    // Not `git_in`: that approves what it makes.
    git_stdout(dir.path(), &["init", "-q", "-b", "main"]);

    let document = handle_tool_call("waylode_insights", &json!({"repo_path": repo})).unwrap();

    let section = &document["coordination"];
    for part in ["open_handoffs", "unread", "remote_peers"] {
        assert!(section[part].is_null(), "{part}: {section}");
    }
    if cfg!(unix) {
        assert_eq!(section["ok"], true, "{section}");
        assert!(section["needs_approval"].is_string(), "{section}");
    } else {
        assert_eq!(section["ok"], false, "{section}");
        assert!(
            section["error"]
                .as_str()
                .expect("no repository is inert on this platform")
                .contains("REPOSITORY_TRUST_REQUIRED"),
            "{section}"
        );
        for part in ["peers", "jobs"] {
            assert!(section[part].is_null(), "{part}: {section}");
        }
    }
}

#[test]
fn the_peers_resource_says_when_its_list_is_a_best_effort() {
    let (_dir, repo) = trusted_git_repo();
    let whole = resources::repo_facet("peers", &repo).unwrap();
    assert_eq!(whole["ok"], true, "{whole}");
    assert_eq!(whole["worktrees_source"], "git");
    assert!(whole["scan_ok"].is_boolean(), "{whole}");

    let _failing = agent_bus::override_peer_worktree_listing(Box::new(|_| {
        Err("git worktree list was refused".into())
    }));
    let partial = resources::repo_facet("peers", &repo).unwrap();
    assert_eq!(partial["ok"], false, "{partial}");
    assert_eq!(partial["worktrees_ok"], false);
    assert_ne!(partial["worktrees_source"], "git");
    assert!(
        partial["error"].as_str().unwrap().contains("refused"),
        "{partial}"
    );
}
