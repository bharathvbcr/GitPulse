// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::engine::agent_bus::{
    create_work_handoff, post_peer_message, post_peer_message_in_reply_to, record_handoff_result,
    transition_work_handoff_as, upsert_peer, AuthorityRequest, HandoffActor, MessageOrigin,
    PeerUpsert, ResultCheck, WorkHandoffOffer, DEFAULT_MAX_HOPS,
};
use crate::ledger::{tail, LedgerEvent};
use crate::trace::links::read;
use serde_json::Value;

/// Said in every free text below. It may be in no row.
const CANARY: &str = "canary-7f3a-private-words";
const LEAD: &str = "claude:lead";
const WORKER: &str = "claude:worker";
const LEAD_SID: &str = "aaaaaaaa-1111-4111-8111-111111111111";
const WORKER_SID: &str = "bbbbbbbb-2222-4222-8222-222222222222";

struct Repo(tempfile::TempDir);

impl Repo {
    fn new() -> Self {
        let dir = crate::test_support::git_repo();
        crate::test_support::trust_repo(dir.path());
        let commit = ["commit", "-q", "--allow-empty", "-m", "base"];
        crate::test_support::git_in(dir.path(), &commit);
        let repo = Self(dir);
        for (id, sid) in [(LEAD, LEAD_SID), (WORKER, WORKER_SID)] {
            let base = PeerUpsert {
                peer_id: Some(id.into()),
                provider: "claude".into(),
                surface: "external_cli".into(),
                provider_session_id: Some(sid.into()),
                worktree_path: repo.path().to_string(),
                ..Default::default()
            };
            upsert_peer(repo.path(), base).unwrap();
        }
        repo
    }

    fn path(&self) -> &str {
        self.0.path().to_str().unwrap()
    }

    fn rows(&self, action: &str) -> Vec<LedgerEvent> {
        let all = tail(self.path(), 0, 500).unwrap();
        all.into_iter().filter(|e| e.action == action).collect()
    }

    fn post(&self, from: &str, to: &str, thread: &str, send: Option<&str>) -> String {
        post_peer_message(
            self.path(),
            MessageOrigin::Agent,
            from,
            Some(to),
            Some(thread),
            "note",
            CANARY,
            None,
            send,
            1,
            DEFAULT_MAX_HOPS,
        )
        .unwrap()
        .msg_id
        .unwrap()
    }

    fn offer(&self, id: &str, authority: Option<AuthorityRequest>) {
        let offer = WorkHandoffOffer {
            handoff_id: Some(id.into()),
            title: CANARY.into(),
            summary: CANARY.into(),
            notes: Some(CANARY.into()),
            steps: vec![CANARY.into()],
            from_peer: LEAD.into(),
            to_peer: WORKER.into(),
            authority,
            ..Default::default()
        };
        create_work_handoff(self.path(), MessageOrigin::Agent, offer).unwrap();
    }

    fn to(&self, id: &str, next: HandoffStatus) {
        let origin = MessageOrigin::Agent;
        let note = Some(CANARY);
        transition_work_handoff_as(self.path(), origin, &worker(), id, next, note, None).unwrap();
    }
}

fn worker() -> HandoffActor {
    HandoffActor {
        peer_id: WORKER.into(),
        session_id: Some(WORKER_SID.into()),
        proven: true,
    }
}

fn detail(row: &LedgerEvent) -> Value {
    serde_json::from_str(row.detail_json.as_deref().unwrap()).unwrap()
}

fn causes(row: &LedgerEvent) -> Vec<String> {
    let (links, cut) = read(&detail(row));
    assert_eq!(cut, 0);
    links.iter().map(ToString::to_string).collect()
}

#[test]
fn each_message_and_each_move_of_a_handoff_leaves_one_row_with_none_of_its_words() {
    let repo = Repo::new();
    let sent = repo.post(LEAD, WORKER, "plans", Some("send-1"));
    assert_eq!(
        repo.post(LEAD, WORKER, "plans", Some("send-1")),
        sent,
        "sent again"
    );
    let limits = AuthorityRequest {
        paths: Some(vec!["src".into()]),
        ..Default::default()
    };
    repo.offer("ho-1", Some(limits));
    repo.to("ho-1", HandoffStatus::Accepted);
    repo.to("ho-1", HandoffStatus::InProgress);
    let check = ResultCheck {
        verified: true,
        commits_ahead: Some(2),
    };
    let head = "c".repeat(40);
    let (next, words) = (HandoffStatus::Completed, Some(CANARY));
    record_handoff_result(
        repo.path(),
        &worker(),
        "ho-1",
        next,
        words,
        Some(&head),
        check,
    )
    .unwrap()
    .unwrap();

    let messages = repo.rows(MESSAGE_ACTION);
    let of_note: Vec<&LedgerEvent> = messages
        .iter()
        .filter(|row| row.object.as_deref() == Some(&sent))
        .collect();
    assert_eq!(of_note.len(), 1, "one send, one row");
    let row = of_note[0];
    assert_eq!(row.actor_kind, "agent");
    assert_eq!(row.session_id.as_deref(), Some(LEAD_SID));
    let said = detail(row);
    assert_eq!(said["kind"], "note");
    assert_eq!(said["thread_key"], "plans");
    assert_eq!(
        (&said["from_peer"], &said["to_peer"]),
        (&LEAD.into(), &WORKER.into())
    );
    assert_eq!(said["to_session"], WORKER_SID);
    assert_eq!(said["handoff_id"], Value::Null);
    assert!(causes(row).is_empty());

    let moves = repo.rows(HANDOFF_ACTION);
    let states: Vec<String> = moves
        .iter()
        .map(|row| detail(row)["status"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(states, ["offered", "accepted", "in_progress", "completed"]);
    for row in &moves {
        assert_eq!(row.object.as_deref(), Some("ho-1"));
        assert_eq!(detail(row)["has_authority"], true);
        let base = row.before_ref.as_deref().unwrap();
        assert_eq!(base.len(), 40, "the commit the work starts from");
    }
    assert!(causes(&moves[0]).is_empty());
    for row in &moves[1..] {
        assert_eq!(causes(row), ["msg:ho-1"], "the offer caused it");
        assert_eq!(row.session_id.as_deref(), Some(WORKER_SID));
    }
    let done = detail(&moves[3]);
    assert_eq!(moves[3].after_ref.as_deref(), Some(head.as_str()));
    assert_eq!(
        (&done["verified"], &done["commits_ahead"]),
        (&true.into(), &2.into())
    );
    assert_eq!(done["closer_proven"], true);

    for row in messages.iter().chain(&moves) {
        let all = serde_json::to_string(row).unwrap();
        assert!(!all.contains("canary"), "{all}");
    }
}

#[test]
fn a_message_names_what_it_answers_and_the_handoff_its_sender_works_under() {
    let repo = Repo::new();
    let first = repo.post(LEAD, WORKER, "plans", None);
    repo.offer("ho-1", None);
    let before = repo.post(WORKER, LEAD, "plans", None);
    repo.to("ho-1", HandoffStatus::Accepted);
    let during = repo.post(WORKER, LEAD, "plans", None);
    let of_lead = repo.post(LEAD, WORKER, "plans", None);
    repo.to("ho-1", HandoffStatus::InProgress);
    let answer = post_peer_message_in_reply_to(
        repo.path(),
        MessageOrigin::Agent,
        WORKER,
        Some(LEAD),
        Some("plans"),
        "note",
        CANARY,
        None,
        None,
        Some(&first),
        1,
        DEFAULT_MAX_HOPS,
    )
    .unwrap()
    .msg_id
    .unwrap();

    let rows = repo.rows(MESSAGE_ACTION);
    let of = |id: &str| {
        let row = rows.iter().find(|row| row.object.as_deref() == Some(id));
        causes(row.unwrap())
    };
    assert!(of(&first).is_empty());
    assert!(of(&before).is_empty(), "not accepted yet");
    assert_eq!(of(&during), ["handoff:ho-1"]);
    assert!(
        of(&of_lead).is_empty(),
        "the offerer does not work under it"
    );
    assert_eq!(of(&answer), [format!("msg:{first}"), "handoff:ho-1".into()]);
    let offered = rows
        .iter()
        .find(|row| row.object.as_deref() == Some("ho-1"));
    assert_eq!(detail(offered.unwrap())["handoff_id"], "ho-1");
}

/// A receiver that used `/clear` twice: the session between the two is named nowhere else.
#[test]
fn a_handoffs_row_names_every_session_its_receiver_went_on_in() {
    let repo = Repo::new();
    repo.offer("ho-1", None);
    repo.to("ho-1", HandoffStatus::Accepted);
    let stored = crate::engine::agent_bus::get_work_handoff(repo.path(), "ho-1").unwrap();
    let mut handoff = stored.unwrap();
    handoff.later_sessions = vec!["second".into(), "third".into()];
    record_handoff(repo.path(), MessageOrigin::Agent, None, &handoff, &[]);
    let said = detail(repo.rows(HANDOFF_ACTION).last().unwrap());
    assert_eq!(said["later_sessions"], json!(["second", "third"]));
    assert_eq!(said["to_session"], "third");
}

/// Every way of not being able to write the row leaves the message and the handoff as they are.
#[test]
fn a_ledger_that_cannot_be_written_costs_the_sender_nothing() {
    let repo = Repo::new();
    // A file where the ledger's folder goes.
    std::fs::write(repo.0.path().join(".devcouncil"), "not a folder").unwrap();
    let sent = repo.post(LEAD, WORKER, "plans", None);
    repo.offer("ho-1", None);
    repo.to("ho-1", HandoffStatus::Accepted);
    let stored = crate::engine::agent_bus::get_work_handoff(repo.path(), "ho-1").unwrap();
    assert_eq!(stored.unwrap().status, HandoffStatus::Accepted);
    let message = crate::engine::agent_bus::get_message_by_id(repo.path(), &sent).unwrap();
    assert!(message.is_some());
}
