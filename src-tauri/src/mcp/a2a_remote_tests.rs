// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The agent tools towards another host: what a send says, who is listed, what a receipt shows,
//! and that nothing from outside is taken for a message of this clone.

use super::a2a_tests::{pending_for, trusted_git_repo};
use super::handle_tool_call;
use crate::agent_mailbox::{Delivery, EnvelopeProvenance, Mailbox};
use crate::engine::agent_bus::{self, remote, MessageOrigin};
use serde_json::{json, Value};
use std::time::SystemTime;

/// A clone with one agent, `peer`, which this process is.
struct Side {
    _dir: tempfile::TempDir,
    repo: String,
    peer: String,
    session: String,
}

impl Side {
    fn new(
        (dir, repo): (tempfile::TempDir, String),
        label: &str,
        callsign: &str,
        session: &str,
    ) -> Self {
        remote::host_identity(&repo, Some(label), false).expect("label");
        let answer = handle_tool_call(
            "waylode_agent_register",
            &json!({
                "repo_path": repo, "provider": "claude", "surface": "terminal",
                "provider_session_id": session, "callsign": callsign,
                "role": "builder", "pid": std::process::id(),
            }),
        )
        .expect("register");
        Self {
            _dir: dir,
            repo,
            peer: answer["peer"]["peer_id"].as_str().expect("an id").into(),
            session: session.into(),
        }
    }

    fn call(&self, tool: &str, mut args: Value) -> Result<Value, String> {
        args["repo_path"] = json!(self.repo);
        handle_tool_call(tool, &args)
    }

    fn send(&self, mut args: Value) -> Value {
        args["from_peer"] = json!(self.peer);
        args["body"] = json!("hello");
        self.call("waylode_agent_send", args).expect("send")
    }

    fn recipient(&self, msg_id: &str) -> Value {
        let status = self
            .call("waylode_agent_status", json!({ "msg_id": msg_id }))
            .expect("status");
        assert_eq!(status["total"], 1, "{status}");
        status["messages"][0]["recipients"][0].clone()
    }

    /// Carries a packet from here to `other`.
    fn carry(&self, to: &str, other: &Self) -> remote::ImportReport {
        let packet = remote::export_packet(&self.repo, to).expect("export");
        remote::mark_exported(&self.repo, &packet).expect("exported");
        remote::import_packet(&other.repo, &packet.bytes).expect("import")
    }
}

/// `desk` (ada) and `laptop` (bob), acquainted. `n` keeps the sessions of the tests apart: they
/// share one mailbox.
fn two_sides(n: u32) -> (Side, Side) {
    use crate::procguard::LockedSpawn;
    let first = trusted_git_repo();
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().to_string_lossy().into_owned();
    let out = std::process::Command::new("git")
        .args(["clone", "-q", &first.1, &path])
        .output_locked()
        .expect("git");
    assert!(out.status.success());
    crate::test_support::trust_repo(dir.path());
    let session = |side: u32| format!("c0c0c0c0-{side:04}-4000-8000-{n:012}");
    let desk = Side::new(first, "desk", "ada", &session(1));
    let laptop = Side::new((dir, path), "laptop", "bob", &session(2));
    desk.carry("laptop", &laptop);
    laptop.carry("desk", &desk);
    (desk, laptop)
}

#[test]
fn a_send_to_another_host_waits_and_its_status_follows_it_there_and_back() {
    let (desk, laptop) = two_sides(1);
    let sent = desk.send(json!({ "to_peer": "bob@laptop", "kind": "ask", "thread_key": "plan" }));
    assert_eq!(sent["ok"], true);
    assert_eq!(sent["delivery_outcome"], "queued_for_export");
    assert_eq!(sent["liveness"], "remote");
    assert_eq!(sent["mailbox"]["deposited"], false);
    assert_eq!(sent["mailbox"]["reason"], "other_host");
    let detail = sent["mailbox"]["detail"].as_str().expect("what to do");
    assert!(detail.contains("wl a2a export --to laptop"), "{detail}");
    assert!(
        detail.contains("Waylode.app/Contents/MacOS"),
        "where wl is: {detail}"
    );
    assert_eq!(sent["remote_host"]["host_label"], "laptop");
    assert_eq!(sent["remote_host"]["stale"], false);
    assert!(sent["to_peer"]
        .as_str()
        .is_some_and(remote::is_remote_peer_id));
    let id = sent["msg_id"].as_str().expect("id");
    let waiting = desk.recipient(id);
    assert_eq!(waiting["delivery_outcome"], "queued_for_export");
    assert_eq!(waiting["mailbox"], "remote_host");
    assert_eq!(waiting["exported_at_ms"], Value::Null);

    let taken = desk.carry("laptop", &laptop);
    let gone = desk.recipient(id);
    assert_eq!(gone["delivery_outcome"], "exported");
    assert!(gone["exported_at_ms"].is_u64());
    assert_eq!(gone["read"], false);

    // The addressee reads it, and the answer goes to the id it came from.
    let inbox = laptop
        .call(
            "waylode_agent_inbox",
            json!({ "for_peer": laptop.peer, "ack": true }),
        )
        .expect("inbox");
    let row = &inbox["messages"][0];
    assert_eq!(row["trust"], "untrusted_teammate_agent");
    assert_eq!(row["remote"]["host_label"], "desk");
    let local = taken.messages[0].local_id.clone().expect("a local id");
    assert_eq!(row["msg_id"], local.as_str());
    let reply = laptop.send(json!({
        "to_peer": row["from_agent"], "in_reply_to": local, "kind": "reply",
    }));
    assert_eq!(reply["delivery_outcome"], "queued_for_export", "{reply}");
    assert_eq!(reply["hop"], 2);
    laptop.carry("desk", &desk);
    let read = desk.recipient(id);
    assert_eq!(read["delivery_outcome"], "read_by_remote");
    assert_eq!(read["read"], true);

    // Waiting for a reply finds it by the kind it was sent as and by what it answers.
    let wait = |args: Value| {
        let mut args = args;
        args["for_peer"] = json!(desk.peer);
        args["timeout_ms"] = json!(0);
        args["ack"] = json!(false);
        desk.call("waylode_agent_wait", args).expect("wait")["messages"]
            .as_array()
            .map_or(0, Vec::len)
    };
    assert_eq!(wait(json!({ "reply_to": id })), 1);
    assert_eq!(
        wait(json!({ "kinds": ["reply"], "from_peer": "bob@laptop" })),
        1
    );
    assert_eq!(wait(json!({ "kinds": ["handoff"] })), 0);
    assert_eq!(wait(json!({ "from_peer": "claude:other" })), 0);

    // The receipt outlives the row.
    let lanes = std::path::Path::new(&desk.repo).join(".git/gitpulse/lanes");
    std::fs::remove_file(lanes.join("messages.json")).expect("the bus");
    assert_eq!(desk.recipient(id)["delivery_outcome"], "read_by_remote");
}

#[test]
fn agents_of_another_host_are_listed_apart_and_a_stale_one_is_still_written_to() {
    let (desk, laptop) = two_sides(2);
    let listed = desk.call("waylode_agent_peers", json!({})).expect("peers");
    assert_eq!(listed["total"], 1, "{listed}");
    assert!(!listed["peers"].to_string().contains("remote:"));
    let elsewhere = &listed["remote_peers"][0];
    assert_eq!(elsewhere["address"], "bob@laptop");
    assert_eq!(elsewhere["liveness"], "remote");
    let shown = |args: Value| {
        desk.call("waylode_agent_peers", args).expect("peers")["remote_peers"]
            .as_array()
            .map_or(usize::MAX, Vec::len)
    };
    assert_eq!(shown(json!({ "role": "Builder" })), 1);
    assert_eq!(shown(json!({ "role": "tester" })), 0);
    assert_eq!(shown(json!({ "provider": "claude" })), 1);
    assert_eq!(shown(json!({ "provider": "agy" })), 0);
    assert_eq!(shown(json!({ "split": "mine" })), 0);

    let lanes = std::path::Path::new(&desk.repo).join(".git/gitpulse/lanes");
    let file = lanes.join("remote_peers.json");
    let mut hosts: Value =
        serde_json::from_slice(&std::fs::read(&file).expect("hosts")).expect("JSON");
    hosts["hosts"][0]["last_seen_ms"] =
        json!(agent_bus::now_epoch_ms() - remote::REMOTE_LEASE_MS - 1);
    std::fs::write(&file, hosts.to_string()).expect("write");
    let listed = desk.call("waylode_agent_peers", json!({})).expect("peers");
    assert_eq!(listed["remote_peers"][0]["liveness"], "remote_stale");
    let sent = desk.send(json!({ "to_peer": "bob@laptop" }));
    assert_eq!(sent["delivery_outcome"], "queued_for_export");
    assert_eq!(sent["liveness"], "remote_stale");
    assert_eq!(sent["remote_host"]["stale"], true);

    // No answer guesses: a name nobody has says so, by kind.
    for (to, code) in [
        ("bob@nowhere", "unknown_host"),
        ("eve@laptop", "remote_peer_not_found"),
        ("ada@desk", "own_host"),
        ("remote:0123456789abcdef:claude:x", "unknown_host"),
    ] {
        let refused = desk
            .call(
                "waylode_agent_send",
                json!({ "from_peer": desk.peer, "to_peer": to, "body": "x" }),
            )
            .expect_err(to);
        assert!(refused.contains(code), "{to}: {code}");
    }
    // Broken state is said, not shown as nobody.
    std::fs::write(&file, "{ no").expect("break");
    let listed = desk.call("waylode_agent_peers", json!({})).expect("peers");
    assert!(listed["remote_peers_error"].is_string(), "{listed}");
    drop(laptop);
}

#[test]
fn a_fan_out_does_not_count_a_queued_copy_as_delivered() {
    let (desk, _laptop) = two_sides(3);
    let both = desk.send(json!({ "to_peers": ["bob@laptop"] }));
    assert_eq!(both["delivery_outcome"], "queued_for_export", "{both}");
    assert_eq!(both["delivered_count"], 0);
    assert_eq!(both["queued_for_export_count"], 1);
    assert_eq!(both["failed_count"], 0);
}

/// A copy its host refused is not sent again, so a retry that reports it as waiting would have
/// the sender wait for good.
#[test]
fn a_retry_of_a_copy_its_host_refused_is_not_reported_as_waiting() {
    let (desk, laptop) = two_sides(31);
    let send = || desk.send(json!({ "msg_id": "again-1", "to_peers": ["bob@laptop"] }));
    assert_eq!(send()["queued_for_export_count"], 1);
    let packet = remote::export_packet(&desk.repo, "laptop").expect("export");
    remote::mark_exported(&desk.repo, &packet).expect("exported");
    // The laptop's build does not take such a message.
    let mut value: Value = serde_json::from_slice(&packet.bytes).expect("JSON");
    value["messages"][0]["from"]["peer_id"] = json!("user");
    let report = remote::import_packet(&laptop.repo, value.to_string().as_bytes()).expect("import");
    assert_eq!(report.messages[0].outcome, "refused", "{report:?}");
    laptop.carry("desk", &desk);

    let again = send();
    assert_eq!(again["queued_for_export_count"], 0, "{again}");
    assert_eq!(again["failed_count"], 1, "{again}");
    assert_ne!(again["delivery_outcome"], "queued_for_export", "{again}");
    let copy = &again["deliveries"][0];
    assert_eq!(copy["delivery_outcome"], "refused_by_host", "{again}");
    let detail = copy["mailbox"]["detail"].as_str().expect("a detail");
    assert!(
        detail.contains("refused this message") && !detail.contains("waits here"),
        "{detail}"
    );
}

#[test]
fn work_that_needs_this_machine_is_not_handed_to_another() {
    let (desk, _laptop) = two_sides(4);
    let refused = desk
        .call(
            "waylode_agent_handoff",
            json!({
                "from_peer": desk.peer, "to_peer": "bob@laptop", "title": "t",
                "summary": "s", "acceptance": ["tests pass"],
            }),
        )
        .expect_err("a handoff");
    assert!(refused.starts_with("other_host"));
    let refused = desk
        .call(
            "waylode_kickoff_agent",
            json!({ "from_agent": desk.peer, "to_agent": "bob@laptop", "task_id": "T-1" }),
        )
        .expect_err("a kickoff");
    assert!(refused.starts_with("other_host"));
    let bus = agent_bus::read_thread_messages(&desk.repo, None, None, 0).expect("bus");
    assert!(bus.messages.is_empty(), "{:?}", bus.messages);
}

/// A teammate envelope this clone did not import carries an id its sender chose. One that spells a
/// local message's id used to be answered with that message, and reading it marked the local
/// message as read.
#[test]
fn a_foreign_envelope_with_a_local_id_neither_shows_nor_reads_the_local_message() {
    let (desk, _laptop) = two_sides(5);
    let local = agent_bus::post_peer_message(
        &desk.repo,
        MessageOrigin::Agent,
        "claude:helper",
        Some("claude:somebody-else"),
        None,
        "note",
        "for somebody else",
        None,
        Some("shared-id"),
        1,
        6,
    )
    .expect("post");
    let provenance = EnvelopeProvenance::TeammatePeerAgent {
        msg_id: "shared-id".into(),
        space_id: "sp".into(),
        from_member: "mallory".into(),
        from_device: "dev".into(),
        from_peer: "claude:mallory".into(),
        provider: "claude".into(),
        branch: String::new(),
        thread_key: String::new(),
        hop: 0,
        max_hops: 6,
        handoff_id: String::new(),
        allow_auto_wake: false,
        repo_root: desk.repo.clone(),
        truncated_in_bus: true,
        labels: Default::default(),
        to_provider: String::new(),
    };
    Mailbox::at_default()
        .expect("mailbox")
        .deposit_with_provenance(
            &desk.session,
            "req-shared",
            "from outside",
            provenance,
            SystemTime::now(),
        )
        .expect("deposit");
    let read = desk
        .call(
            "waylode_agent_inbox",
            json!({ "for_peer": desk.peer, "ack": true }),
        )
        .expect("inbox");
    let rows = read["messages"].as_array().expect("rows");
    assert_eq!(rows.len(), 1, "{read}");
    assert_eq!(rows[0]["body"], "from outside");
    assert_eq!(rows[0]["msg_id"], "teammate:shared-id");
    assert_eq!(
        rows[0]["trust"], "untrusted_teammate_agent",
        "hop 0 is a claim"
    );
    assert_eq!(read["ack_error"], Value::Null);
    assert_eq!(
        Mailbox::at_default()
            .expect("mailbox")
            .status(&desk.session, "req-shared"),
        Delivery::Claimed
    );
    let kept = agent_bus::get_message_by_id(&desk.repo, local.msg_id.as_deref().expect("id"))
        .expect("read")
        .expect("row");
    assert!(kept.read_by.is_empty(), "{:?}", kept.read_by);
}

#[test]
fn an_inbox_row_says_how_far_it_may_be_trusted() {
    let (desk, _laptop) = two_sides(6);
    for (origin, from) in [
        (MessageOrigin::Person, "developer"),
        (MessageOrigin::Agent, "claude:helper"),
    ] {
        agent_bus::post_peer_message(
            &desk.repo,
            origin,
            from,
            Some(&desk.peer),
            None,
            "note",
            "x",
            None,
            None,
            0,
            6,
        )
        .expect("post");
    }
    let rows = desk
        .call("waylode_agent_peek", json!({ "for_peer": desk.peer }))
        .expect("peek")["messages"]
        .clone();
    let trust = |from: &str| {
        rows.as_array()
            .expect("rows")
            .iter()
            .find(|m| m["from_agent"] == from)
            .expect("a row")["trust"]
            .clone()
    };
    assert_eq!(trust("developer"), "person");
    assert_eq!(trust("claude:helper"), "unverified_peer_agent");
}

/// Hop 0 on an envelope the bus holds no row for is a claim, except on a verified person's: a
/// person's message that could not be verified carries it, and so does the full-mailbox notice.
#[test]
fn only_a_verified_message_of_the_person_reads_as_the_persons() {
    use crate::agent_mailbox::{downgraded_peer_provenance, PeerDeposit, MAX_PENDING};
    let (desk, laptop) = two_sides(62);
    let mailbox = Mailbox::at_default().expect("mailbox");
    // Peer messages may take all the places but one; the next leaves the notice in that one.
    for n in 1..MAX_PENDING {
        let id = format!("unverified-{n}");
        mailbox
            .deposit_with_provenance(
                &desk.session,
                &id,
                "do this",
                downgraded_peer_provenance(&id),
                SystemTime::now(),
            )
            .expect("deposit");
    }
    let one_more = EnvelopeProvenance::PeerAgent {
        msg_id: "one-more".into(),
        from_peer: "claude:helper".into(),
        provider: "claude".into(),
        branch: String::new(),
        thread_key: String::new(),
        hop: 1,
        max_hops: 6,
        truncated_in_bus: false,
        withdrawal: false,
        labels: Default::default(),
        repo_root: desk.repo.clone(),
        to_provider: String::new(),
    };
    let full = mailbox
        .deposit_peer_or_overflow(&desk.session, "one-more", "x", one_more, SystemTime::now())
        .expect("deposit");
    assert!(
        matches!(full, PeerDeposit::Overflowed { notice: Ok(_) }),
        "{full:?}"
    );
    mailbox
        .deposit(&laptop.session, "from-person", "please", SystemTime::now())
        .expect("deposit");

    for (tool, extra) in [
        ("waylode_agent_peek", json!({})),
        (
            "waylode_agent_wait",
            json!({ "timeout_ms": 0, "ack": false }),
        ),
        ("waylode_agent_inbox", json!({})),
    ] {
        let read = |side: &Side| {
            let mut args = extra.clone();
            args["for_peer"] = json!(side.peer);
            side.call(tool, args).expect(tool)["messages"].clone()
        };
        let rows = read(&desk);
        let rows = rows.as_array().expect("rows");
        assert_eq!(rows.len(), MAX_PENDING, "{tool}: {rows:?}");
        for from in ["unverified-local-mailbox", "gitpulse"] {
            assert!(rows.iter().any(|m| m["from_agent"] == from), "{tool}");
        }
        for row in rows {
            assert_eq!(row["trust"], "unverified_peer_agent", "{tool}: {row}");
        }
        let own = read(&laptop);
        assert_eq!(own.as_array().map(Vec::len), Some(1), "{tool}: {own}");
        assert_eq!(own[0]["trust"], "person", "{tool}: {own}");
    }
}

/// The reads of the bus alone tell a person's own row from an agent's.
#[test]
fn every_read_of_the_bus_tells_the_persons_row_from_an_agents() {
    let (desk, _laptop) = two_sides(63);
    for (origin, from) in [
        (MessageOrigin::Person, "developer"),
        (MessageOrigin::Agent, "claude:helper"),
    ] {
        agent_bus::post_thread_message(
            &desk.repo,
            origin,
            from,
            None,
            Some("plan"),
            "note",
            "x",
            None,
        )
        .expect("post");
    }
    let lane = desk
        .call("waylode_worktree_inbox", json!({}))
        .expect("the lane inbox");
    let inbox = desk
        .call("waylode_inbox_read", json!({}))
        .expect("the threads");
    let facet = super::resources::repo_facet("threads", &desk.repo)
        .unwrap_or_else(|_| panic!("the threads resource"));
    for (read, rows) in [
        ("waylode_worktree_inbox", &lane["messages"]),
        ("waylode_inbox_read", &inbox["threads"][0]["messages"]),
        ("waylode://threads", &facet["threads"][0]["messages"]),
    ] {
        assert_eq!(rows.as_array().map(Vec::len), Some(2), "{read}: {rows}");
        assert_eq!(rows[0]["trust"], "person", "{read}");
        assert_eq!(rows[1]["trust"], "unverified_peer_agent", "{read}");
    }
}

/// Three reads gave an imported message with nothing that said it was another host's word.
#[test]
fn every_read_of_the_bus_says_an_imported_row_is_untrusted() {
    let (desk, laptop) = two_sides(61);
    desk.send(json!({ "to_peer": "bob@laptop", "kind": "ask", "thread_key": "plan" }));
    desk.carry("laptop", &laptop);
    let lane = laptop
        .call("waylode_worktree_inbox", json!({}))
        .expect("the lane inbox");
    let inbox = laptop
        .call("waylode_inbox_read", json!({}))
        .expect("the threads");
    let facet = super::resources::repo_facet("threads", &laptop.repo)
        .unwrap_or_else(|_| panic!("the threads resource"));
    for (read, rows) in [
        ("waylode_worktree_inbox", &lane["messages"]),
        ("waylode_inbox_read", &inbox["threads"][0]["messages"]),
        ("waylode://threads", &facet["threads"][0]["messages"]),
    ] {
        assert_eq!(rows.as_array().map(Vec::len), Some(1), "{read}: {rows}");
        assert_eq!(rows[0]["remote"]["host_label"], "desk", "{read}");
        assert_eq!(rows[0]["trust"], "untrusted_teammate_agent", "{read}");
    }
    // A thread shown without its messages still shows the latest one.
    let brief = laptop
        .call("waylode_inbox_read", json!({ "include_messages": false }))
        .expect("the threads");
    for thread in [&brief["threads"][0], &facet["threads"][0]] {
        assert_eq!(thread["latest_msg"]["trust"], "untrusted_teammate_agent");
    }
}

#[test]
fn an_ask_taken_back_before_it_was_exported_never_leaves() {
    let (desk, laptop) = two_sides(7);
    let withdraw = |thread: &str| {
        agent_bus::withdraw_open_ask(
            &desk.repo,
            MessageOrigin::Agent,
            &desk.peer,
            thread,
            "no longer needed",
            Default::default(),
        )
    };
    desk.send(json!({ "to_peer": "bob@laptop", "kind": "ask", "thread_key": "q" }));
    let done = withdraw("q").expect("withdraw");
    let answer = super::a2a::retract_withdrawn_asks(&desk.repo, &done);
    assert_eq!(answer["undelivered_copies_removed"], 1, "{answer}");
    assert!(desk.carry("laptop", &laptop).messages.is_empty());

    // Once it has gone, only a message can follow it.
    desk.send(json!({ "to_peer": "bob@laptop", "kind": "ask", "thread_key": "r" }));
    assert_eq!(desk.carry("laptop", &laptop).messages.len(), 1);
    let done = withdraw("r").expect("withdraw");
    let answer = super::a2a::retract_withdrawn_asks(&desk.repo, &done);
    assert_eq!(answer["undelivered_copies_removed"], 0, "{answer}");
    assert_eq!(answer["delivery_outcome"], "queued_for_export", "{answer}");
    assert_eq!(pending_for(&laptop.session), 1);
}

/// MCP-2 across hosts: the brief goes in the packet, and here it is only what the other host says.
#[test]
fn a_change_brief_crosses_as_a_claim_and_is_dropped_once_answered() {
    let (desk, laptop) = two_sides(40);
    std::fs::write(std::path::Path::new(&desk.repo).join("wip.rs"), "x").unwrap();
    let sent = desk.send(json!({ "to_peer": "bob@laptop", "include_change_brief": true }));
    let made = &sent["message"]["change_brief"];
    assert_eq!(made["trust"], "computed_in_this_clone", "{sent}");
    let packet = remote::export_packet(&desk.repo, "laptop").expect("export");
    let text = String::from_utf8(packet.bytes).expect("text");
    assert!(text.contains("wip.rs"), "{text}");
    assert!(!text.contains("computed_in_this_clone"), "{text}");

    desk.carry("laptop", &laptop);
    let inbox = laptop
        .call("waylode_agent_inbox", json!({ "for_peer": laptop.peer }))
        .expect("inbox");
    let got = &inbox["messages"][0];
    assert_eq!(got["trust"], "untrusted_teammate_agent", "{got}");
    let brief = &got["change_brief"];
    assert_eq!(brief["trust"], "unverified_claim", "{got}");
    assert_eq!(brief["head_oid"], made["head_oid"]);
    assert_eq!(brief["files"], made["files"]);
    assert_eq!(brief["impact"]["ok"], false, "{brief}");
    // Why there is no answer crosses; where this clone sits on its machine does not.
    let why = brief["impact"]["error"].as_str().expect("a reason");
    assert!(why.contains("No devmap database"), "{why}");
    assert!(!why.contains(&desk.repo), "{why}");

    laptop.carry("desk", &desk);
    let outbox = std::path::Path::new(&desk.repo).join(".git/gitpulse/lanes/remote_outbox.json");
    let outbox = std::fs::read_to_string(outbox).expect("outbox");
    assert!(!outbox.contains("wip.rs"), "{outbox}");
}
