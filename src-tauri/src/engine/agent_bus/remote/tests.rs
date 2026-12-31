// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Two clones of one repository and the packets between them, the hostile ones included.

use super::*;
use crate::agent_mailbox::Delivery;
use crate::engine::agent_bus::{
    ack_messages, get_message_by_id, list_inbox_threads, post_labelled_message, post_peer_message,
    require_agent_sender, upsert_peer_checked, NamePolicy, PeerRichUpsert, PeerUpsert,
};
use crate::test_support::{commit_at, git_in, git_repo, git_stdout, refusal_code, trust_repo};
use serde_json::json;
use std::path::PathBuf;

/// One clone, with its host label and one live agent of a session of its own.
struct Host {
    dir: tempfile::TempDir,
    label: &'static str,
    agent: String,
    session: String,
}

impl Host {
    fn at(dir: tempfile::TempDir, label: &'static str, callsign: &str) -> Self {
        let mut host = Self {
            dir,
            label,
            agent: String::new(),
            session: String::new(),
        };
        host_identity(host.repo(), Some(label), false).expect("label");
        (host.agent, host.session) = host.register(callsign);
        host
    }

    fn repo(&self) -> &str {
        self.dir.path().to_str().expect("UTF-8")
    }

    fn lanes(&self) -> PathBuf {
        lanes_dir_for_repo(self.repo()).expect("lanes").1
    }

    fn id(&self) -> String {
        host_identity(self.repo(), None, false).expect("id").host_id
    }

    /// A live agent whose session no other test has: every test process shares one mailbox.
    fn register(&self, callsign: &str) -> (String, String) {
        let session = uuid_v4();
        let peer = upsert_peer_checked(
            self.repo(),
            PeerRichUpsert {
                base: PeerUpsert {
                    provider: "claude".into(),
                    surface: "external_cli".into(),
                    provider_session_id: Some(session.clone()),
                    callsign: Some(callsign.into()),
                    names: NamePolicy::Refuse,
                    worktree_path: self.repo().into(),
                    pid: Some(std::process::id()),
                    proc_start_ns: crate::workbench::process_birth::started_unix_nanos(
                        std::process::id(),
                    ),
                    turn_state: Some("running".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
            None,
        )
        .unwrap_or_else(|e| {
            let refused = e.into_command_error().into_message();
            panic!("{callsign} registers: {}", refusal_code(&refused))
        });
        (peer.peer_id, session)
    }

    /// What `waylode_agent_send` does for an agent of another host.
    fn send(&self, to: &str, kind: &str, body: &str, reply_to: Option<&str>) -> String {
        let target = resolve_remote_target(self.repo(), to)
            .expect("resolves")
            .expect("a remote address");
        let row = post_labelled_message(
            self.repo(),
            MessageOrigin::Agent,
            &self.agent,
            Some(&target.peer_id),
            Some("plan"),
            kind,
            body,
            None,
            None,
            reply_to,
            1,
            DEFAULT_MAX_HOPS,
            MessageLabels::default(),
        )
        .expect("posts");
        let held = queue_for_export(self.repo(), &target, &row, reply_to).expect("queues");
        assert_eq!(held.delivery_outcome, "queued_for_export");
        row.msg_id.expect("an id")
    }

    /// The packet for `to` as the channel gets it, recorded as written.
    fn packet(&self, to: &str) -> Vec<u8> {
        let export = export_packet(self.repo(), to)
            .unwrap_or_else(|e| panic!("the packet for {to}: {}", refusal_code(e.message())));
        mark_exported(self.repo(), &export).expect("recorded");
        export.bytes
    }

    fn import(&self, bytes: &[u8]) -> ImportReport {
        import_packet(self.repo(), bytes)
            .unwrap_or_else(|e| panic!("the import: {}", refusal_code(e.message())))
    }

    fn refuses(&self, bytes: &[u8]) -> String {
        import_packet(self.repo(), bytes)
            .expect_err("refused")
            .into_message()
    }

    fn outcome(&self, msg_id: &str) -> OutboxView {
        outbox_states(self.repo())
            .expect("outbox")
            .into_iter()
            .find(|v| v.msg_id == msg_id)
            .expect("an entry")
    }

    fn rows(&self) -> Vec<AgentBusMessage> {
        read_messages_readonly(&self.lanes().join(MESSAGES_FILE))
            .expect("messages")
            .messages
    }

    fn row(&self, local_id: &str) -> Option<AgentBusMessage> {
        get_message_by_id(self.repo(), local_id).expect("reads")
    }

    fn state(&self, file: &str) -> Value {
        serde_json::from_slice(&std::fs::read(self.lanes().join(file)).expect(file)).expect(file)
    }

    fn put(&self, file: &str, value: &Value) {
        std::fs::write(self.lanes().join(file), value.to_string()).expect(file);
    }

    fn envelope_status(&self, id: &str) -> Delivery {
        Mailbox::at_default()
            .expect("mailbox")
            .status(&self.session, id)
    }
}

fn uuid_v4() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("random");
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = hex_of(&b);
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    )
}

/// A repository with one commit and a clone of it. Neither has a remote another host could name,
/// so the shared root commit is what makes them one repository.
fn two_clones() -> (tempfile::TempDir, tempfile::TempDir) {
    let first = git_repo();
    let mut salt = [0u8; 4];
    getrandom::fill(&mut salt).expect("random");
    commit_at(
        first.path(),
        &format!("root {}", hex_of(&salt)),
        1_700_000_000,
        "a@b.test",
    );
    let second = tempfile::tempdir().expect("dir");
    git_in(
        first.path(),
        &[
            "clone",
            "-q",
            first.path().to_str().expect("UTF-8"),
            second.path().to_str().expect("UTF-8"),
        ],
    );
    trust_repo(second.path());
    (first, second)
}

/// `desk` and `laptop`, each of which has read a packet from the other.
fn acquainted() -> (Host, Host) {
    let (first, second) = two_clones();
    let desk = Host::at(first, "desk", "ada");
    let laptop = Host::at(second, "laptop", "bob");
    laptop.import(&desk.packet("laptop"));
    desk.import(&laptop.packet("desk"));
    (desk, laptop)
}

/// `packet` with `edit` applied, as someone who can write to the channel would.
fn edited(packet: &[u8], edit: impl FnOnce(&mut Value)) -> Vec<u8> {
    let mut value: Value = serde_json::from_slice(packet).expect("JSON");
    edit(&mut value);
    value.to_string().into_bytes()
}

#[test]
fn a_message_goes_over_is_answered_and_its_read_receipt_comes_back() {
    let (desk, laptop) = acquainted();
    let (hosts, peers) = remote_registry(desk.repo()).expect("registry");
    assert_eq!(hosts.len(), 1);
    assert_eq!(hosts[0].label.as_deref(), Some("laptop"));
    assert_eq!(peers.len(), 1, "{peers:?}");
    assert_eq!(peers[0].address, "bob@laptop");
    assert_eq!(
        peers[0].peer_id,
        format!("remote:{}:{}", laptop.id(), laptop.agent)
    );
    assert_eq!(
        (peers[0].liveness.as_str(), peers[0].stale),
        ("remote", false)
    );

    let sent = desk.send("bob@laptop", "ask", "which port?", None);
    let packet = desk.packet("laptop");
    assert_eq!(desk.outcome(&sent).delivery_outcome, "exported");
    assert!(desk.outcome(&sent).exported_at_ms.is_some());

    let read = laptop.import(&packet);
    assert!(read.complete(), "{read:?}");
    let got = &read.messages[0];
    assert_eq!(got.outcome, "mailbox", "{got:?}");
    let local = got.local_id.clone().expect("a local id");
    assert!(local.starts_with(LOCAL_ID_PREFIX));
    assert_eq!(laptop.envelope_status(&local), Delivery::Pending);
    let row = laptop.row(&local).expect("a row");
    assert_eq!(
        row.from_agent,
        format!("remote:{}:{}", desk.id(), desk.agent)
    );
    assert_eq!(row.to_agent.as_deref(), Some(laptop.agent.as_str()));
    assert_eq!(row.kind, "remote_ask");
    assert_eq!(
        row.thread_key.as_deref(),
        Some(format!("rt:{}:plan", desk.id()).as_str())
    );
    let origin = row.remote.expect("its origin");
    assert_eq!(origin.host_label.as_deref(), Some("desk"));
    assert_eq!(
        (origin.msg_id.as_str(), origin.kind.as_str()),
        (sent.as_str(), "ask")
    );

    // Received is not read. Nor is it read when somebody else reads it.
    laptop.register("eve");
    assert_eq!(
        ack_messages(laptop.repo(), "eve", std::slice::from_ref(&local)).ok(),
        Some(1)
    );
    desk.import(&laptop.packet("desk"));
    assert_eq!(desk.outcome(&sent).delivery_outcome, "received_by_host");
    assert!(desk.outcome(&sent).read_at_ms.is_none());

    // The answer is sent to the id the message came from, and names what it answers.
    ack_messages(laptop.repo(), &laptop.agent, std::slice::from_ref(&local)).expect("read");
    let answer = laptop.send(&row.from_agent, "reply", "8080", Some(&local));
    let back = desk.import(&laptop.packet("desk"));
    assert_eq!(desk.outcome(&sent).delivery_outcome, "read_by_remote");
    assert!(desk.outcome(&sent).read_at_ms.is_some());
    let here = desk
        .row(back.messages[0].local_id.as_deref().expect("id"))
        .expect("the answer");
    assert_eq!(here.body, "8080");
    let origin = here.remote.expect("its origin");
    assert_eq!(origin.in_reply_to.as_deref(), Some(sent.as_str()));
    assert_eq!(origin.msg_id, answer);
    assert_eq!(here.hop, Some(2), "a hop count goes with the message");
}

#[test]
fn a_packet_is_ascii_and_its_text_arrives_as_written() {
    let (desk, laptop) = acquainted();
    let body = "caf\u{e9} \u{2014} \u{201c}\u{65e5}\u{672c}\u{201d} \u{1f40b} \\u00e9\n\"q\"";
    desk.send("bob@laptop", "note", body, None);
    let packet = desk.packet("laptop");
    assert!(packet.is_ascii(), "{}", String::from_utf8_lossy(&packet));
    let read = laptop.import(&packet);
    assert!(read.complete(), "{read:?}");
    let local = read.messages[0].local_id.as_deref().expect("a local id");
    assert_eq!(laptop.row(local).expect("a row").body, body);
}

#[test]
fn a_packet_is_measured_as_it_is_written() {
    let (desk, _laptop) = acquainted();
    desk.send("bob@laptop", "note", "x", None);
    // 10 messages that are 2.4 MB in UTF-8 and three times that as escapes.
    let mut outbox = desk.state(OUTBOX_FILE);
    let mut entry = outbox["entries"][0].clone();
    entry["message"]["branch"] = json!("\u{e9}".repeat(120_000));
    let entries: Vec<Value> = (0..10)
        .map(|n| {
            let mut entry = entry.clone();
            entry["message"]["msg_id"] = json!(format!("long-{n}"));
            entry
        })
        .collect();
    outbox["entries"] = json!(entries);
    desk.put(OUTBOX_FILE, &outbox);

    let export = export_packet(desk.repo(), "laptop")
        .unwrap_or_else(|e| panic!("the packet: {}", refusal_code(e.message())));
    assert!(export.bytes.len() <= MAX_PACKET_BYTES);
    assert_eq!(export.report.bytes, export.bytes.len());
    assert!(export.report.messages > 0);
    assert!(export.report.messages_left > 0, "{:?}", export.report);
    assert_eq!(export.report.messages + export.report.messages_left, 10);
}

#[test]
fn a_whole_packet_is_refused_for_what_it_is_and_changes_nothing() {
    let (desk, laptop) = acquainted();
    let sent = desk.send("bob@laptop", "note", "hello", None);
    let good = desk.packet("laptop");
    let before = (laptop.rows().len(), laptop.state(REMOTE_PEERS_FILE));

    let mut huge = good.clone();
    huge.resize(MAX_PACKET_BYTES + 1, b' ');
    assert!(laptop.refuses(&huge).starts_with("packet_too_large"));
    assert!(laptop.refuses(b" \n ").starts_with("packet_empty"));
    assert!(laptop
        .refuses(b"not a packet")
        .starts_with("packet_malformed"));
    assert!(laptop.refuses(b"[1]").starts_with("packet_malformed"));
    let deep = [b"{\"format\":".as_slice(), &[b'['; 200_000]].concat();
    assert!(laptop.refuses(&deep).starts_with("packet_malformed"));
    let deep_closed = [vec![b'['; 100_000], vec![b']'; 100_000]].concat();
    assert!(laptop.refuses(&deep_closed).starts_with("packet_malformed"));

    let newer = edited(&good, |p| p["version"] = json!(PACKET_VERSION + 1));
    assert!(laptop.refuses(&newer).starts_with("packet_newer"));
    let other_format = edited(&good, |p| p["format"] = json!("something"));
    assert!(laptop
        .refuses(&other_format)
        .starts_with("packet_malformed"));
    let odd_type = edited(&good, |p| p["messages"][0]["body"] = json!(7));
    assert!(laptop.refuses(&odd_type).starts_with("packet_malformed"));
    let many = edited(&good, |p| {
        let one = p["messages"][0].clone();
        p["messages"] = json!(vec![one; MAX_PACKET_MESSAGES + 1]);
    });
    assert!(laptop.refuses(&many).starts_with("packet_too_large"));
    for bad in ["", "DESK", "zzzzzzzzzzzzzzzz", "../../../../etc/x"] {
        let bad_host = edited(&good, |p| p["from_host"]["host_id"] = json!(bad));
        assert!(
            laptop.refuses(&bad_host).starts_with("packet_malformed"),
            "{bad}"
        );
    }

    assert!(desk.refuses(&good).starts_with("own_packet"));
    let elsewhere = edited(&good, |p| p["to"]["host_id"] = json!("0123456789abcdef"));
    assert!(laptop.refuses(&elsewhere).starts_with("wrong_addressee"));
    let nobody = edited(&good, |p| p["to"] = json!({}));
    assert!(laptop.refuses(&nobody).starts_with("wrong_addressee"));

    let other_repo = edited(&good, |p| {
        p["repo"]["roots"] = json!([digest_of("waylode-a2a-root-v1", "0000")]);
    });
    assert!(laptop.refuses(&other_repo).starts_with("wrong_repo"));
    let no_repo = edited(&good, |p| p["repo"] = json!({}));
    assert!(laptop.refuses(&no_repo).starts_with("repo_unidentified"));

    assert_eq!(
        before,
        (laptop.rows().len(), laptop.state(REMOTE_PEERS_FILE))
    );
    // An unknown field is left out, so a later version can add one.
    let extended = edited(&good, |p| p["new_field"] = json!({ "a": 1 }));
    assert_eq!(laptop.import(&extended).messages[0].msg_id, sent);
}

#[test]
fn two_clones_need_one_remote_in_common_and_a_fork_is_another_repository() {
    let same = [
        "https://github.com/Acme/App.git",
        "git@github.com:acme/app",
        "ssh://git@github.com:22/acme/app.git/",
        "https://token@GitHub.com/acme/app",
    ];
    for url in same {
        assert_eq!(
            remote_place(url).as_deref(),
            Some("github.com/acme/app"),
            "{url}"
        );
    }
    for local in [
        "/srv/app.git",
        "../app",
        "file:///srv/app",
        "C:\\src\\app",
        "http://localhost:3000/acme/app",
        "http://127.0.0.1/acme/app",
        "http://[::1]:80/acme/app",
        "git@github.com:",
    ] {
        assert_eq!(remote_place(local), None, "{local}");
    }
    let digests = |remotes: &[&str], roots: &[&str]| PacketRepo {
        remotes: remotes.iter().map(ToString::to_string).collect(),
        roots: roots.iter().map(ToString::to_string).collect(),
    };
    let code = |a: &PacketRepo, b: &PacketRepo| {
        require_same_repo(a, b)
            .err()
            .map(|e| e.message().split(':').next().unwrap_or("").to_string())
    };
    // An upstream both have is enough; a fork with only its own remote is not, same history or no.
    assert_eq!(
        code(&digests(&["a", "up"], &[]), &digests(&["b", "up"], &[])),
        None
    );
    assert_eq!(
        code(&digests(&["a"], &["r"]), &digests(&["b"], &["r"])).as_deref(),
        Some("wrong_repo")
    );
    assert_eq!(code(&digests(&[], &["r"]), &digests(&["b"], &["r"])), None);
    assert_eq!(
        code(&digests(&[], &[]), &digests(&["b"], &["r"])).as_deref(),
        Some("repo_unidentified")
    );
}

#[test]
fn a_message_that_arrives_again_is_not_taken_again_even_after_its_row_is_gone() {
    let (desk, laptop) = acquainted();
    desk.send("bob@laptop", "note", "once", None);
    let packet = desk.packet("laptop");
    let first = laptop.import(&packet);
    let local = first.messages[0].local_id.clone().expect("id");
    let rows = laptop.rows().len();
    let again = laptop.import(&packet);
    assert_eq!(again.messages[0].outcome, "duplicate");
    assert!(again.complete());
    assert_eq!(laptop.rows().len(), rows);

    // The bus drops its oldest rows; the ledger still knows the message.
    let mut bus = laptop.state(MESSAGES_FILE);
    bus["messages"] = json!([]);
    laptop.put(MESSAGES_FILE, &bus);
    assert!(laptop.row(&local).is_none());
    let evicted = laptop.import(&packet);
    assert_eq!(evicted.messages[0].outcome, "duplicate");
    assert!(laptop.rows().is_empty());

    // A read from the mailbox still counts as one, and still comes back as a receipt.
    ack_messages(laptop.repo(), &laptop.agent, std::slice::from_ref(&local)).expect("read");
    let ledger = laptop.state(LEDGER_FILE);
    assert!(ledger["entries"][0]["read_at_ms"].is_u64(), "{ledger}");

    // What the ledger itself has forgotten is too old to take, not new.
    let mut state: LedgerState = read_state(&laptop.lanes(), LEDGER_FILE).expect("ledger");
    state.trim(now_epoch_ms(), 0);
    assert!(state.entries.is_empty());
    write_state(&laptop.lanes(), LEDGER_FILE, &state).expect("write");
    let forgotten = laptop.import(&packet);
    assert_eq!(forgotten.messages[0].outcome, "too_old");
    assert!(!forgotten.complete());
    assert!(laptop.rows().is_empty());
}

#[test]
fn an_import_that_stopped_halfway_is_finished_by_reading_the_packet_again() {
    let (desk, laptop) = acquainted();
    desk.send("bob@laptop", "note", "twice?", None);
    let packet = desk.packet("laptop");
    let local = laptop.import(&packet).messages[0]
        .local_id
        .clone()
        .expect("id");
    let set_stage = |stage: &str| {
        let mut ledger = laptop.state(LEDGER_FILE);
        ledger["entries"][0]["stage"] = json!(stage);
        laptop.put(LEDGER_FILE, &ledger);
    };
    let copies = |host: &Host| {
        host.rows()
            .iter()
            .filter(|m| m.msg_id.as_deref() == Some(local.as_str()))
            .count()
    };

    // Stopped after the ledger, before the row: no receipt goes out, and the row is made.
    set_stage("pending");
    let mut bus = laptop.state(MESSAGES_FILE);
    bus["messages"] = json!([]);
    laptop.put(MESSAGES_FILE, &bus);
    let export = export_packet(laptop.repo(), "desk").expect("export");
    assert_eq!(
        export.report.receipts, 0,
        "an unfinished import is not received"
    );
    let resumed = laptop.import(&packet);
    assert!(resumed.complete(), "{resumed:?}");
    assert_ne!(resumed.messages[0].outcome, "duplicate");
    assert_eq!(copies(&laptop), 1);
    assert_eq!(laptop.state(LEDGER_FILE)["entries"][0]["stage"], "done");

    // Stopped after the row, before the ledger said so: still one row.
    set_stage("pending");
    laptop.import(&packet);
    assert_eq!(copies(&laptop), 1);
    assert_eq!(laptop.state(LEDGER_FILE)["entries"][0]["stage"], "done");
}

#[test]
fn what_the_other_host_would_refuse_for_its_sender_is_not_queued() {
    let (desk, _laptop) = acquainted();
    let target = resolve_remote_target(desk.repo(), "bob@laptop")
        .expect("resolves")
        .expect("a remote address");
    let row = post_labelled_message(
        desk.repo(),
        MessageOrigin::Person,
        "developer",
        Some(&target.peer_id),
        Some("plan"),
        "reply",
        "from the person",
        None,
        None,
        None,
        1,
        DEFAULT_MAX_HOPS,
        MessageLabels::default(),
    )
    .expect("posts here");
    let why = queue_for_export(desk.repo(), &target, &row, None)
        .expect_err("not queued")
        .into_message();
    assert!(why.starts_with("not_an_agent:"));
    assert!(outbox_states(desk.repo()).expect("outbox").is_empty());
}

#[test]
fn no_packet_can_speak_as_the_person_waylode_or_a_local_agent() {
    let (desk, laptop) = acquainted();
    desk.send("bob@laptop", "note", "hello", None);
    let good = desk.packet("laptop");
    for (n, forged) in [
        "user",
        "developer",
        "Human",
        "manvi-steward",
        "gitpulse",
        "waylode",
        "waylode:delivery",
        "remote:0123456789abcdef:x",
        "all",
        "role:lead",
        "us\u{200b}er",
        "claude:a\u{202e}b",
        "",
    ]
    .into_iter()
    .enumerate()
    {
        let packet = edited(&good, |p| {
            p["messages"][0]["from"]["peer_id"] = json!(forged);
            p["messages"][0]["msg_id"] = json!(format!("forged-{n}"));
        });
        let report = laptop.import(&packet);
        assert_eq!(report.messages[0].outcome, "refused", "{forged:?}");
        assert!(report.messages[0].reason.is_some(), "{forged:?}");
        assert!(!report.complete());
        // Read again it is refused still: it was never taken.
        let again = laptop.import(&packet);
        assert_eq!(again.messages, report.messages, "{forged:?}");
        assert!(!again.complete());
    }
    assert!(laptop.rows().is_empty(), "{:?}", laptop.rows());

    // A peer list with such names loses them and keeps the rest.
    let packet = edited(&good, |p| {
        let mut fake = p["peers"][0].clone();
        fake["peer_id"] = json!("user");
        let mut disguised = p["peers"][0].clone();
        disguised["peer_id"] = json!("claude:real");
        disguised["callsign"] = json!("user");
        disguised["role"] = json!("manvi-steward");
        p["peers"] = json!([fake, disguised]);
        p["created_at_ms"] = json!(now_epoch_ms());
    });
    assert_eq!(laptop.import(&packet).peers_refused, 1);
    let (_, peers) = remote_registry(laptop.repo()).expect("registry");
    assert_eq!(peers.len(), 1);
    assert_eq!((&peers[0].callsign, &peers[0].role), (&None, &None));

    // Named like a local agent, it is still the other host's.
    let packet = edited(&good, |p| {
        p["messages"][0]["from"]["peer_id"] = json!(laptop.agent);
        p["messages"][0]["msg_id"] = json!("same-name");
    });
    let report = laptop.import(&packet);
    let row = laptop
        .row(report.messages[0].local_id.as_deref().expect("id"))
        .expect("row");
    assert_eq!(
        row.from_agent,
        format!("remote:{}:{}", desk.id(), laptop.agent)
    );
}

#[test]
fn the_remote_names_are_reserved_on_this_side() {
    let (desk, _laptop) = acquainted();
    let remote = format!("remote:{}:claude:x", desk.id());
    for name in [remote.as_str(), "remote:x", " Remote:x"] {
        assert!(require_agent_sender(name).is_err(), "{name}");
    }
    let refused = upsert_peer_checked(
        desk.repo(),
        PeerRichUpsert {
            base: PeerUpsert {
                peer_id: Some(remote.clone()),
                provider: "claude".into(),
                surface: "external_cli".into(),
                names: NamePolicy::Refuse,
                ..Default::default()
            },
            ..Default::default()
        },
        None,
    );
    assert!(refused.is_err());
    let post = |origin, from: &str, id: Option<&str>| {
        post_peer_message(
            desk.repo(),
            origin,
            from,
            Some("ada"),
            None,
            "note",
            "x",
            None,
            id,
            1,
            6,
        )
    };
    assert!(post(MessageOrigin::Agent, &remote, None).is_err());
    assert!(post(MessageOrigin::RemoteAgent, "claude:x", None).is_err());
    // An id that reads like an imported message's would let a local post stand for one.
    assert!(post(MessageOrigin::Agent, "claude:x", Some("rmt-0001")).is_err());
}

#[test]
fn another_hosts_message_closes_no_ask_and_joins_no_thread() {
    let (desk, laptop) = acquainted();
    let ask = post_peer_message(
        laptop.repo(),
        MessageOrigin::Agent,
        &laptop.agent,
        Some("claude:helper"),
        Some("plan"),
        "ask",
        "ship it?",
        None,
        None,
        1,
        6,
    )
    .expect("ask");
    let open = |host: &Host| {
        list_inbox_threads(host.repo(), None, None)
            .expect("threads")
            .into_iter()
            .find(|t| t.thread_key == "plan")
            .expect("the thread")
    };
    assert_eq!(open(&laptop).status, "open");
    desk.send("bob@laptop", "note", "x", None);
    let good = desk.packet("laptop");
    for (n, kind) in [
        "reply",
        "settle",
        "settled",
        "withdraw",
        "withdrawn",
        "answer",
        "handoff",
    ]
    .into_iter()
    .enumerate()
    {
        let packet = edited(&good, |p| {
            let m = &mut p["messages"][0];
            m["msg_id"] = json!(format!("close-{n}"));
            m["kind"] = json!(kind);
            m["thread_key"] = json!("plan");
            m["in_reply_to"] =
                json!({ "host_id": laptop.id(), "msg_id": ask.msg_id.clone().unwrap() });
        });
        let report = laptop.import(&packet);
        let local = report.messages[0].local_id.clone().expect("taken");
        let row = laptop.row(&local).expect("row");
        assert_eq!(row.kind, format!("remote_{kind}"));
        assert_ne!(row.thread_key.as_deref(), Some("plan"));
        let thread = open(&laptop);
        assert_eq!(thread.status, "open", "{kind}");
        assert_eq!(thread.messages.len(), 1, "{kind}");
    }
    // Reserved kinds are the steward's and the handoff engine's, whatever the thread.
    for kind in ["system_steward", "resource_directive", "delivery_expired"] {
        assert!(local_kind(kind).starts_with("remote_"), "{kind}");
    }
    let hidden = edited(&good, |p| {
        p["messages"][0]["msg_id"] = json!("hidden-kind");
        p["messages"][0]["kind"] = json!("no\u{200b}te");
    });
    assert_eq!(laptop.import(&hidden).messages[0].outcome, "refused");
    let hidden = edited(&good, |p| {
        p["messages"][0]["msg_id"] = json!("hidden-thread");
        p["messages"][0]["thread_key"] = json!("pl\u{2060}an");
    });
    assert_eq!(laptop.import(&hidden).messages[0].outcome, "refused");
    let to_all = edited(&good, |p| {
        p["messages"][0]["msg_id"] = json!("to-all");
        p["messages"][0]["to"] = json!("all");
    });
    assert_eq!(laptop.import(&to_all).messages[0].outcome, "refused");
}

#[test]
fn nothing_private_to_this_machine_is_in_a_packet() {
    let (desk, _laptop) = acquainted();
    let root = desk.repo().to_string();
    let secret = format!("ghp_{}", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");
    let home = std::env::var("HOME").expect("HOME");
    desk.send(
        "bob@laptop",
        "note",
        &format!("token {secret}, see {root}/src/a.rs and {home}/notes.txt, not {root}x"),
        None,
    );
    // An agent known only by its process, which the listing names by pid.
    let mut peers = desk.state(super::super::PEERS_FILE);
    let mut by_pid = peers["peers"][0].clone();
    by_pid["peer_id"] = json!(format!("codex:pid-{}", std::process::id()));
    by_pid["provider"] = json!("codex");
    by_pid["provider_session_id"] = Value::Null;
    by_pid["callsign"] = json!("cod");
    by_pid["status_note"] = json!(format!("in {root}/x with {secret}"));
    peers["peers"].as_array_mut().expect("peers").push(by_pid);
    desk.put(super::super::PEERS_FILE, &peers);

    let text = String::from_utf8(desk.packet("laptop")).expect("UTF-8");
    let packet: Value = serde_json::from_str(&text).expect("JSON");
    assert_eq!(packet["messages"][0]["kind"], "note");
    let body = packet["messages"][0]["body"].as_str().expect("body");
    assert!(body.contains("see ./src/a.rs and ~/notes.txt"), "{body}");
    assert!(!text.contains(&secret), "{text}");
    assert!(!text.contains(&format!("{root}/")), "{text}");
    assert!(!text.contains("pid-"), "{text}");
    assert!(
        !text.contains(&format!("\"{}\"", std::process::id())),
        "{text}"
    );
    for key in [
        "pid",
        "worktree_path",
        "hostname",
        "transcript_path",
        "session_id",
    ] {
        assert!(!text.contains(&format!("\"{key}\"")), "{key}: {text}");
    }
    let hostname = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    if hostname.trim().len() > 4 {
        assert!(!text.contains(hostname.trim()), "{text}");
    }
    // The bus row, which stays here, keeps the text as sent.
    assert!(desk.rows().iter().any(|m| m.body.contains(&root)));
    // Which repository it is goes over as a digest, never as an address.
    git_in(
        desk.dir.path(),
        &[
            "remote",
            "add",
            "up",
            "https://git.example.test/secret/project.git",
        ],
    );
    let text = String::from_utf8(desk.packet("laptop")).expect("UTF-8");
    assert!(!text.contains("example.test"), "{text}");
}

#[test]
fn a_bearer_token_with_no_header_name_is_masked_in_a_packet() {
    let (desk, _laptop) = acquainted();
    let token = ["opaque7token", "8value9x2k4"].concat();
    desk.send(
        "bob@laptop",
        "note",
        &format!("call it with Bearer {token} and see {}/a.rs", desk.repo()),
        None,
    );
    let text = String::from_utf8(desk.packet("laptop")).expect("UTF-8");
    assert!(!text.contains(&token), "{text}");
    let packet: Value = serde_json::from_str(&text).expect("JSON");
    let body = packet["messages"][0]["body"].as_str().expect("body");
    assert!(body.starts_with("call it with Bearer "), "{body}");
    assert!(body.ends_with(" and see ./a.rs"), "{body}");
}

#[test]
fn a_message_id_that_looks_like_a_credential_is_not_queued() {
    let (desk, _laptop) = acquainted();
    let secret = format!("ghp_{}", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");
    let target = resolve_remote_target(desk.repo(), "bob@laptop")
        .expect("resolves")
        .expect("a remote address");
    let row = post_labelled_message(
        desk.repo(),
        MessageOrigin::Agent,
        &desk.agent,
        Some(&target.peer_id),
        Some("plan"),
        "note",
        "hello",
        None,
        Some(&secret),
        None,
        1,
        DEFAULT_MAX_HOPS,
        MessageLabels::default(),
    )
    .expect("posts here");
    let why = queue_for_export(desk.repo(), &target, &row, None)
        .expect_err("not queued")
        .into_message();
    assert!(why.starts_with("msg_id_credential:"));
    assert!(!why.contains(&secret), "the reason does not repeat it");
    assert!(outbox_states(desk.repo()).expect("outbox").is_empty());

    // One that an earlier build let go still says what became of it.
    desk.send("bob@laptop", "note", "hello", None);
    let mut outbox = desk.state(OUTBOX_FILE);
    outbox["entries"][0]["message"]["msg_id"] = json!(secret);
    desk.put(OUTBOX_FILE, &outbox);
    assert!(queue_for_export(desk.repo(), &target, &row, None).is_err());
    outbox["entries"][0]["stage"] = json!("read");
    desk.put(OUTBOX_FILE, &outbox);
    let held = queue_for_export(desk.repo(), &target, &row, None).expect("known");
    assert_eq!(held.delivery_outcome, "read_by_remote");
}

/// Ids an earlier build stored: a message's, the one it answers and one to give a receipt for.
#[test]
fn a_stored_id_that_looks_like_a_credential_stays_here_and_the_rest_of_the_packet_goes() {
    let (desk, laptop) = acquainted();
    let secret = format!("ghp_{}", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");
    desk.send("bob@laptop", "note", "kept back", None);
    let sent = desk.send("bob@laptop", "note", "goes over", None);
    let mut outbox = desk.state(OUTBOX_FILE);
    outbox["entries"][0]["message"]["msg_id"] = json!(secret);
    outbox["entries"][1]["message"]["in_reply_to"] =
        json!({ "host_id": desk.id(), "msg_id": secret });
    desk.put(OUTBOX_FILE, &outbox);
    let now = now_epoch_ms();
    let taken = |msg_id: &str, local_id: &str| {
        json!({
            "host_id": laptop.id(), "msg_id": msg_id, "local_id": local_id,
            "stage": "done", "from_peer": "claude:a", "kind": "note",
            "created_at_ms": now, "changed_at_ms": now,
        })
    };
    let entries = [taken(&secret, "rmt-a"), taken("m1", "rmt-b")];
    desk.put(LEDGER_FILE, &json!({ "version": 1, "entries": entries }));

    let export = export_packet(desk.repo(), "laptop").expect("the rest goes");
    let text = String::from_utf8(export.bytes.clone()).expect("UTF-8");
    assert!(!text.contains(&secret), "{text}");
    let packet: Value = serde_json::from_str(&text).expect("JSON");
    assert_eq!((export.report.messages, export.report.receipts), (1, 1));
    assert_eq!(packet["messages"][0]["msg_id"], json!(sent));
    assert!(packet["messages"][0].get("in_reply_to").is_none());
    assert_eq!(packet["receipts"][0]["msg_id"], "m1");
    let note = export.report.note.expect("the person is told");
    assert!(note.starts_with("1 message(s)"), "{note}");
    assert_eq!(laptop.import(&export.bytes).messages[0].outcome, "mailbox");
}

#[cfg(unix)]
#[test]
fn the_files_are_private_and_a_link_in_place_of_one_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    let (desk, laptop) = acquainted();
    let sent = desk.send("bob@laptop", "note", "x", None);
    let packet = desk.packet("laptop");
    laptop.import(&packet);
    for (host, file) in [
        (&desk, OUTBOX_FILE),
        (&laptop, HOST_FILE),
        (&laptop, REMOTE_PEERS_FILE),
        (&laptop, LEDGER_FILE),
    ] {
        let mode = std::fs::metadata(host.lanes().join(file))
            .expect(file)
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "{file}");
    }

    for file in [HOST_FILE, REMOTE_PEERS_FILE, LEDGER_FILE, OUTBOX_FILE] {
        let path = laptop.lanes().join(file);
        let kept = std::fs::read(&path).ok();
        let away = laptop.lanes().join("elsewhere.json");
        std::fs::write(&away, kept.as_deref().unwrap_or(b"{}")).expect("copy");
        let _ = std::fs::remove_file(&path);
        std::os::unix::fs::symlink(&away, &path).expect("link");
        assert!(
            laptop.refuses(&packet).starts_with("remote_state_refused"),
            "{file}"
        );
        std::fs::remove_file(&path).expect("unlink");
        if let Some(bytes) = kept {
            std::fs::write(&path, bytes).expect("restore");
        }
    }
    // An unreadable ledger refuses too: taken as empty, it would let every message in again.
    let ledger = laptop.lanes().join(LEDGER_FILE);
    let kept = std::fs::read(&ledger).expect("ledger");
    std::fs::write(&ledger, b"{ not json").expect("break");
    let rows = laptop.rows().len();
    assert!(import_packet(laptop.repo(), &packet).is_err());
    assert_eq!(laptop.rows().len(), rows);
    std::fs::write(&ledger, kept).expect("restore");
    assert_eq!(laptop.import(&packet).messages[0].msg_id, sent);
}

#[test]
fn an_address_names_exactly_one_agent_or_says_why_not() {
    let (desk, laptop) = acquainted();
    let code = |selector: &str| {
        resolve_remote_target(desk.repo(), selector)
            .expect_err("refused")
            .message()
            .split(':')
            .next()
            .unwrap_or("")
            .to_string()
    };
    let one = |selector: &str| {
        resolve_remote_target(desk.repo(), selector)
            .expect("resolves")
            .expect("remote")
    };
    let id = one("bob@laptop").peer_id;
    for same in [
        "BOB@Laptop".to_string(),
        "@bob@laptop".to_string(),
        format!("bob@{}", laptop.id()),
        format!("{}@laptop", laptop.agent),
        id.clone(),
    ] {
        assert_eq!(one(&same).peer_id, id, "{same}");
    }
    assert_eq!(
        resolve_remote_target(desk.repo(), "@ada").expect("local"),
        None
    );
    assert_eq!(
        resolve_remote_target(desk.repo(), "ada").expect("local"),
        None
    );
    assert_eq!(code("bob@nowhere"), "unknown_host");
    assert_eq!(code("remote:0123456789abcdef:claude:x"), "unknown_host");
    assert_eq!(code("remote:short"), "unknown_host");
    assert_eq!(code("eve@laptop"), "remote_peer_not_found");
    assert_eq!(
        code(&format!("remote:{}:claude:x", laptop.id())),
        "remote_peer_not_found"
    );
    assert_eq!(code("ada@desk"), "own_host");

    // A role or branch of the other host is no address.
    let mut hosts = desk.state(REMOTE_PEERS_FILE);
    hosts["hosts"][0]["peers"][0]["role"] = json!("lead");
    let mut twin = hosts["hosts"][0]["peers"][0].clone();
    twin["peer_id"] = json!("claude:twin");
    hosts["hosts"][0]["peers"]
        .as_array_mut()
        .expect("peers")
        .push(twin);
    desk.put(REMOTE_PEERS_FILE, &hosts);
    assert_eq!(code("lead@laptop"), "remote_peer_not_found");
    assert_eq!(code("bob@laptop"), "ambiguous_remote_peer");
    assert_eq!(one("claude:twin@laptop").liveness, "remote");

    // A second host that calls itself the same is not guessed at.
    let mut other = hosts["hosts"][0].clone();
    other["host_id"] = json!("0123456789abcdef");
    hosts["hosts"].as_array_mut().expect("hosts").push(other);
    desk.put(REMOTE_PEERS_FILE, &hosts);
    assert_eq!(code("claude:twin@laptop"), "ambiguous_host");
    assert_eq!(
        one("claude:twin@0123456789abcdef").host_id,
        "0123456789abcdef"
    );

    // Old news is still an address, and says it is old.
    for host in hosts["hosts"].as_array_mut().expect("hosts") {
        host["last_seen_ms"] = json!(now_epoch_ms() - REMOTE_LEASE_MS - 1000);
    }
    desk.put(REMOTE_PEERS_FILE, &hosts);
    assert_eq!(one(&id).liveness, "remote_stale");
    let (views, peers) = remote_registry(desk.repo()).expect("registry");
    assert!(views.iter().all(|h| h.stale) && peers.iter().all(|p| p.stale));
}

#[test]
fn a_host_answers_only_for_its_own_mail_and_never_takes_an_answer_back() {
    let (desk, laptop) = acquainted();
    let sent = desk.send("bob@laptop", "note", "x", None);
    let answer = |state: &str, from: &str| {
        edited(&laptop.packet("desk"), |p| {
            p["from_host"]["host_id"] = json!(from);
            p["created_at_ms"] = json!(now_epoch_ms());
            p["receipts"] = json!([{ "msg_id": sent, "state": state, "read_at_ms": 5 }]);
        })
    };
    // Nothing has gone out yet, so nothing can have been read.
    assert_eq!(
        desk.import(&answer("read", &laptop.id())).receipts_applied,
        0
    );
    assert_eq!(desk.outcome(&sent).delivery_outcome, "queued_for_export");
    desk.packet("laptop");
    assert_eq!(
        desk.import(&answer("read", "0123456789abcdef"))
            .receipts_applied,
        0
    );
    assert_eq!(
        desk.import(&answer("read", &laptop.id())).receipts_applied,
        1
    );
    assert_eq!(desk.outcome(&sent).delivery_outcome, "read_by_remote");
    assert_eq!(
        desk.import(&answer("received", &laptop.id()))
            .receipts_applied,
        0
    );
    assert_eq!(
        desk.import(&answer("refused", &laptop.id()))
            .receipts_applied,
        0
    );
    assert_eq!(desk.outcome(&sent).delivery_outcome, "read_by_remote");
}

#[test]
fn an_exported_message_is_offered_until_it_is_answered_and_an_old_packet_brings_nobody_back() {
    let (desk, laptop) = acquainted();
    let sent = desk.send("bob@laptop", "note", "lost once", None);
    let lost = desk.packet("laptop");
    let second: Value = serde_json::from_slice(&desk.packet("laptop")).expect("JSON");
    assert_eq!(
        second["messages"][0]["msg_id"],
        json!(sent),
        "offered again"
    );
    assert_eq!(desk.outcome(&sent).export_count, 2);
    laptop.import(second.to_string().as_bytes());
    desk.import(&laptop.packet("desk"));
    let third: Value = serde_json::from_slice(&desk.packet("laptop")).expect("JSON");
    assert_eq!(
        third["messages"],
        json!([]),
        "answered, so no longer offered"
    );

    // The newer packet lists nobody; the older one, late, does not bring the agent back.
    let empty = edited(third.to_string().as_bytes(), |p| {
        p["peers"] = json!([]);
        p["created_at_ms"] = json!(now_epoch_ms());
    });
    assert!(laptop.import(&empty).peers_updated);
    let late = edited(&lost, |p| p["created_at_ms"] = json!(1));
    assert!(!laptop.import(&late).peers_updated);
    assert_eq!(remote_registry(laptop.repo()).expect("registry").1, vec![]);
}

#[test]
fn a_message_can_be_taken_back_only_before_a_packet_holds_it() {
    let (desk, _laptop) = acquainted();
    let first = desk.send("bob@laptop", "ask", "x", None);
    assert_eq!(
        withdraw_from_outbox(desk.repo(), &first).ok(),
        Some(Some(true))
    );
    assert_eq!(withdraw_from_outbox(desk.repo(), &first).ok(), Some(None));
    let second = desk.send("bob@laptop", "ask", "y", None);
    let packet: Value = serde_json::from_slice(&desk.packet("laptop")).expect("JSON");
    assert_eq!(packet["messages"].as_array().map(Vec::len), Some(1));
    assert_eq!(
        withdraw_from_outbox(desk.repo(), &second).ok(),
        Some(Some(false))
    );
}

#[test]
fn another_host_cannot_fill_this_clone() {
    let (desk, laptop) = acquainted();
    desk.send("bob@laptop", "note", "x", None);
    let one = desk.packet("laptop");
    let batch = |round: usize| {
        edited(&one, |p| {
            let m = p["messages"][0].clone();
            let copies: Vec<Value> = (0..MAX_PACKET_MESSAGES)
                .map(|n| {
                    let mut m = m.clone();
                    m["msg_id"] = json!(format!("fill-{round}-{n}"));
                    m["hop"] = json!(4_000_000);
                    m
                })
                .collect();
            p["messages"] = json!(copies);
        })
    };
    let first = laptop.import(&batch(0));
    assert!(first.complete(), "{first:?}");
    let in_mailbox = first
        .messages
        .iter()
        .filter(|m| m.outcome == "mailbox")
        .count();
    assert_eq!(
        in_mailbox, MAX_REMOTE_PENDING,
        "half of a mailbox stays free"
    );
    let second = laptop.import(&batch(1));
    assert!(
        second.messages.iter().all(|m| m.outcome == "deferred"),
        "{second:?}"
    );
    assert!(!second.complete());
    assert_eq!(laptop.rows().len(), MAX_UNREAD_REMOTE_ROWS);
    // Whatever count a packet claims, it is held to one a message here could reach.
    assert!(laptop
        .rows()
        .iter()
        .all(|m| m.max_hops.is_none() && m.hop < Some(200)));

    // Read, they make room, and what was deferred is taken then: it was never put in the ledger.
    let ids: Vec<String> = laptop
        .rows()
        .iter()
        .filter_map(|m| m.msg_id.clone())
        .collect();
    ack_messages(laptop.repo(), &laptop.agent, &ids).expect("read");
    assert!(laptop.import(&batch(1)).complete());

    // The envelopes wake nobody: an agent another host could wake would be one it could run.
    let envelopes = Mailbox::at_default()
        .expect("mailbox")
        .peek_pending(
            &laptop.session,
            crate::agent_mailbox::MAX_PENDING,
            SystemTime::now(),
        )
        .expect("peek");
    assert!(!envelopes.is_empty());
    for envelope in &envelopes {
        assert!(
            matches!(
                &envelope.provenance,
                EnvelopeProvenance::TeammatePeerAgent {
                    allow_auto_wake: false,
                    ..
                }
            ),
            "{:?}",
            envelope.provenance
        );
    }
}

#[test]
fn a_message_for_nobody_known_waits_on_the_bus_and_its_sender_is_told() {
    let (desk, laptop) = acquainted();
    let sent = desk.send("bob@laptop", "note", "x", None);
    let packet = edited(&desk.packet("laptop"), |p| {
        p["messages"][0]["to"] = json!("claude:gone");
    });
    let report = laptop.import(&packet);
    assert_eq!(report.messages[0].outcome, "bus_only");
    assert!(report.messages[0].reason.is_some());
    desk.import(&laptop.packet("desk"));
    let told = desk.outcome(&sent);
    assert_eq!(told.delivery_outcome, "received_by_host");
    assert!(told.reason.is_some_and(|why| why.contains("claude:gone")));
}

#[test]
fn a_long_agent_id_still_fits_and_stays_apart_from_its_neighbour() {
    let host = "0123456789abcdef";
    let long = format!("claude:{}", "a".repeat(200));
    let id = remote_peer_id(host, &long);
    assert!(id.len() <= 128, "{}", id.len());
    assert!(is_remote_peer_id(&id));
    assert_ne!(id, remote_peer_id(host, &format!("{long}b")));
    let key = local_thread_key(host, Some(&"t".repeat(300)), "m");
    assert!(key.len() <= 80, "{}", key.len());
    assert_ne!(
        local_message_id(host, "m"),
        local_message_id("fedcba9876543210", "m")
    );
}

#[test]
fn a_copied_clone_gets_an_id_of_its_own() {
    let (desk, _laptop) = acquainted();
    let before = desk.id();
    let after = host_identity(desk.repo(), None, true).expect("new id");
    assert_ne!(after.host_id, before);
    assert_eq!(after.label.as_deref(), Some(desk.label));
    assert!(is_host_id(&after.host_id));
    for bad in [
        "",
        "Desk",
        "a b",
        "user",
        "waylode",
        "-x",
        "0123456789abcdef",
        "d\u{e9}sk",
    ] {
        assert!(
            host_identity(desk.repo(), Some(bad), false).is_err(),
            "{bad:?}"
        );
    }
    // The packet says which host by an id and the label its person chose, never the machine's name.
    let head = git_stdout(desk.dir.path(), &["rev-parse", "HEAD"]);
    assert!(!String::from_utf8(desk.packet("laptop"))
        .expect("UTF-8")
        .contains(head.trim()));
}

#[test]
fn a_path_is_rewritten_wherever_it_is_written_and_a_longer_name_is_not() {
    let home = "/Users/alice";
    for (text, clean) in [
        ("see file:///Users/alice/app/a.rs", "see file://~/app/a.rs"),
        (
            "vscode://file/Users/alice/app/x:3",
            "vscode://file~/app/x:3",
        ),
        ("cc -I/Users/alice/app/inc", "cc -I~/app/inc"),
        ("-L/Users/alice/lib -lx", "-L~/lib -lx"),
        ("a=/Users/alice;b", "a=~;b"),
        ("/mnt/Users/alice/x", "/mnt~/x"),
        ("\u{201c}/Users/alice/x\u{201d}", "\u{201c}~/x\u{201d}"),
        ("fixtures/Users/alice/app", "fixtures/Users/alice/app"),
        ("./tests/Users/alice/app", "./tests/Users/alice/app"),
        ("/Users/alice2/app", "/Users/alice2/app"),
        // In JSON text.
        (r"Look at\n/Users/alice/app", r"Look at\n~/app"),
        (r"a\u2014/Users/alice/app", r"a\u2014~/app"),
        (r"a\ud83d\ude00/Users/alice/app", r"a\ud83d\ude00~/app"),
        // A letter or a sign of a path, written as an escape, is a part of it all the same.
        (
            r"fixtures\u0078/Users/alice/app",
            r"fixtures\u0078/Users/alice/app",
        ),
        (r"a\u002Db/Users/alice/app", r"a\u002Db/Users/alice/app"),
        (
            r"at\nfixtures/Users/alice/app",
            r"at\nfixtures/Users/alice/app",
        ),
        (r"look\n/Users/alice/x", r"look\n~/x"),
        (
            r"Look at\n/other\nfixtures/Users/alice/app\n/Users/alice/x",
            r"Look at\n/other\nfixtures/Users/alice/app\n~/x",
        ),
        (r"look\\n/Users/alice/x", r"look\\n/Users/alice/x"),
    ] {
        for any_case in [false, true] {
            assert_eq!(replace_path(text, home, "~", any_case), clean, "{text}");
        }
    }
}

#[test]
fn a_path_in_another_letter_case_is_rewritten_where_case_is_ignored() {
    for (path, text, clean) in [
        ("/Users/alice", "in /users/ALICE/app", "in ~/app"),
        // `\u{130}` is one of the letters whose lower case has another length.
        (
            "/Users/alice",
            "\u{130}caf\u{e9} /users/alice/\u{130}/b",
            "\u{130}caf\u{e9} ~/\u{130}/b",
        ),
        ("/Users/jos\u{e9}", "/users/JOS\u{e9}/a", "~/a"),
        ("/Users/alice", "/users/alice2/app", "/users/alice2/app"),
        ("/Users/alice", "/users/alice\u{e9}", "/users/alice\u{e9}"),
        ("/Users/alice", "tests/users/alice/a", "tests/users/alice/a"),
        ("/Users/alice", "file:///users/alice/a", "file://~/a"),
        (
            "/Users/alice",
            "GET https://api.example.test/users/alice/keys",
            "GET https://api.example.test/users/alice/keys",
        ),
        // The line break of JSON text ends a web address.
        (
            "/Users/alice",
            r"see https://a.example/x\n/users/alice/app",
            r"see https://a.example/x\n~/app",
        ),
        (r"C:\Users\alice", r"c:\users\Alice\app", r"~\app"),
        (r"C:\Users\alice", r"c:\users\alicia", r"c:\users\alicia"),
    ] {
        assert_eq!(replace_path(text, path, "~", true), clean, "{text}");
        assert_eq!(replace_path(text, path, "~", false), text, "{text}");
    }
}

#[test]
fn a_windows_path_in_the_json_body_of_an_ask_is_rewritten() {
    let (desk, _laptop) = acquainted();
    let mut peer = desk.state(super::super::PEERS_FILE)["peers"][0].clone();
    peer["worktree_path"] = json!(r"C:\Users\alice\app");
    let peer: PeerRecord = serde_json::from_value(peer).expect("a peer");
    let cleaner = Cleaner::new(desk.dir.path(), &[peer]);
    let ask = |text: &str| json!({ "title": "which?", "text": text }).to_string();
    for (text, clean) in [
        (r"see C:\Users\alice\app\src\a.rs", r"see .\src\a.rs"),
        ("look:\nC:\\Users\\alice\\app", "look:\n."),
        ("look\nC:\\Users\\alice\\app\\b", "look\n.\\b"),
        ("C:/Users/alice/app/c", "./c"),
        (r"C:\Users\alice\app2\d", r"C:\Users\alice\app2\d"),
    ] {
        assert_eq!(cleaner.body(&ask(text)), ask(clean), "{text}");
        assert_eq!(cleaner.body(text), clean, "{text}");
    }
}

/// Whichever way this machine names a Windows checkout, no way to write it leaves in a packet.
#[test]
fn a_windows_checkout_is_masked_however_it_is_written() {
    let on_a_drive = &[r"D:\work\app", "D:/work/app", "/d/work/app"][..];
    for (known, written) in [
        ("D:/work/app", on_a_drive),
        (r"D:\work\app", on_a_drive),
        (r"\\?\D:\work\app", on_a_drive),
        (
            r"\\?\UNC\host\share\app",
            &[r"\\host\share\app", "//host/share/app"],
        ),
    ] {
        let mut paths = spellings(known);
        paths.sort_by_key(|path| std::cmp::Reverse(path.len()));
        let masked = |text: &str| {
            paths.iter().fold(text.to_string(), |text, known| {
                replace_path(&text, known, ".", false)
            })
        };
        for path in written.iter().copied().chain([known]) {
            let text = format!("see {path} now");
            assert_eq!(masked(&text), "see . now", "{path} of {known}");
            // The body of a structured ask, and of a post with a title, is JSON.
            let json = serde_json::to_string(&text).expect("JSON");
            assert_eq!(masked(&json), "\"see . now\"", "{json} of {known}");
            for before in [
                "Look at\n",
                "a:\r\n",
                "in\t",
                "x\u{b}",
                "cc\n-I",
                "at\n/mnt",
            ] {
                let json = serde_json::to_string(&format!("{before}{path}\nnow")).expect("JSON");
                let clean = serde_json::to_string(&format!("{before}.\nnow")).expect("JSON");
                assert_eq!(masked(&json), clean, "{json} of {known}");
            }
        }
        for other in [
            "src/d/work/app",
            "/d/work/app2",
            r"at\nsrc/d/work/app",
            r"src\new/d/work/app",
            "https://example.com/d/work/app/+/123",
            "see (http://example.com:8080/#/d/work/app)",
            "https://example.com/a/d/work/app",
            "HTTPS://example.com/d/work/app/+/123",
            "[http://[::1]/d/work/app/+/123]",
            "http://[::1]:8080/#/d/work/app",
            "https://example.test/path;v/d/work/app",
            "https://example.test/a;v=1.2/d/work/app",
            "https://example.test/a;v=1/b/d/work/app",
        ] {
            assert_eq!(masked(other), other, "{known}");
        }
    }
    let of_git_bash = "/d/work/app";
    for (text, clean) in [
        ("https://a.example, /d/work/app", "https://a.example, ."),
        (r"https://a.example\n/d/work/app", r"https://a.example\n."),
        (
            "https://a.example/?at=/d/work/app",
            "https://a.example/?at=.",
        ),
        (
            "https://a.example/x;at=/d/work/app",
            "https://a.example/x;at=.",
        ),
        ("https://a.example;/d/work/app", "https://a.example;."),
        // The next one of a list, or the next command.
        (
            "https://a.example/v3/index.json;/d/work/app/x",
            "https://a.example/v3/index.json;./x",
        ),
        (
            "https://a.example/x;flags=-I/d/work/app",
            "https://a.example/x;flags=-I.",
        ),
        (
            "https://a.example/x;src=file:/d/work/app",
            "https://a.example/x;src=file:.",
        ),
        (
            "https://a.example/x;cwd=.:/d/work/app",
            "https://a.example/x;cwd=.:.",
        ),
        (
            "url=https://a.example/x at=/d/work/app",
            "url=https://a.example/x at=.",
        ),
        ("file:///d/work/app", "file://."),
        ("[https://a.example]/d/work/app", "[https://a.example]."),
    ] {
        assert_eq!(replace_path(text, of_git_bash, ".", false), clean, "{text}");
    }
    // Each path is looked at from the start of its word, so a run of backslashes is read as often.
    let began = std::time::Instant::now();
    for (run, is_line_break) in [(4000, false), (4001, true)] {
        let run = "\\".repeat(run);
        let text = format!("a{run}n{}", of_git_bash.repeat(200));
        let first = if is_line_break { "." } else { of_git_bash };
        let masked = replace_path(&text, of_git_bash, ".", false);
        assert!(masked.starts_with(&format!("a{run}n{first}")));
    }
    // A tenth of a second, where a run read again from each of its backslashes takes half a minute.
    let patient = crate::test_support::coverage_relaxed(std::time::Duration::from_secs(8));
    assert!(began.elapsed() < patient);
    assert_eq!(spellings("/home/me/app"), ["/home/me/app"]);
}

#[test]
fn a_host_with_much_to_say_about_itself_stops_no_receipt_and_no_message() {
    let (desk, laptop) = acquainted();
    // 63 other hosts, with much to say each.
    let mut registry = laptop.state(REMOTE_PEERS_FILE);
    let filler = |n: usize, peers: usize| {
        let peers: Vec<Value> = (0..peers)
            .map(|p| {
                json!({ "peer_id": format!("claude:{p}"), "provider": "claude",
                        "status_note": "x".repeat(400), "skills": vec!["y".repeat(60); 8] })
            })
            .collect();
        json!({ "host_id": format!("{n:016x}"), "label": null,
                "last_seen_ms": now_epoch_ms() - 1000 - n as u64, "peers": peers })
    };
    let hosts = registry["hosts"].as_array_mut().expect("hosts");
    for n in 1..MAX_REMOTE_HOSTS {
        hosts.push(filler(n, 40));
    }
    laptop.put(REMOTE_PEERS_FILE, &registry);

    let sent = desk.send("bob@laptop", "note", "still here", None);
    let mut packet: Value = serde_json::from_slice(&desk.packet("laptop")).expect("JSON");
    packet["created_at_ms"] = json!(now_epoch_ms());
    let read = laptop.import(packet.to_string().as_bytes());
    assert!(read.complete(), "{read:?}");
    let size = std::fs::metadata(laptop.lanes().join(REMOTE_PEERS_FILE))
        .expect("a registry")
        .len();
    assert!(size <= MAX_REGISTRY_BYTES as u64 + 1024, "{size}");
    // The one just heard from stays; the ones heard from longest ago went.
    let kept: RemotePeersState = read_state(&laptop.lanes(), REMOTE_PEERS_FILE).expect("reads");
    assert!(kept.hosts.iter().any(|h| h.host_id == desk.id()));
    assert!(kept.hosts.len() < MAX_REMOTE_HOSTS);
    assert!(!kept
        .hosts
        .iter()
        .any(|h| h.host_id == format!("{:016x}", MAX_REMOTE_HOSTS - 1)));
    desk.import(&laptop.packet("desk"));
    assert_eq!(desk.outcome(&sent).delivery_outcome, "received_by_host");
}

#[test]
fn one_hosts_messages_push_out_no_other_hosts() {
    let now = now_epoch_ms();
    let entry = |host: &str, n: usize, stage: LedgerStage| LedgerEntry {
        host_id: host.into(),
        msg_id: format!("m{n}"),
        local_id: format!("rmt-{host}-{n}"),
        stage,
        reason: None,
        from_peer: String::new(),
        kind: "note".into(),
        to_peer: None,
        in_reply_to: None,
        created_at_ms: now - 1000 + n as u64,
        changed_at_ms: now,
        read_at_ms: None,
        told: None,
        told_at_ms: None,
    };
    let mut state = LedgerState::default();
    // The other host's one message is the oldest, unread, and its envelope is still in a mailbox.
    let mut quiet = entry("aaaaaaaaaaaaaaaa", 0, LedgerStage::Done);
    quiet.created_at_ms = now - 60_000;
    state.entries.push(quiet);
    let noisy = "bbbbbbbbbbbbbbbb";
    for n in 0..MAX_REFUSED_PER_HOST + 40 {
        state.entries.push(entry(noisy, n, LedgerStage::Refused));
    }
    state.trim(now, MAX_LEDGER_ENTRIES);
    assert_eq!(state.entries.len(), 1 + MAX_REFUSED_PER_HOST);
    assert!(state.index_of("aaaaaaaaaaaaaaaa", "m0").is_some());
    assert!(state.index_of(noisy, "m0").is_none(), "the oldest went");
    // A refused message was never taken, so forgetting it closes nothing to later ones.
    assert!(state.floors.is_empty(), "{:?}", state.floors);

    // Over the cap as well: from the host that holds most, and never what is still needed.
    for n in 0..20 {
        let mut read = entry(noisy, 1000 + n, LedgerStage::Done);
        read.read_at_ms = Some(now);
        state.entries.push(read);
    }
    state.trim(now, 10);
    assert_eq!(state.entries.len(), 10);
    assert!(state.index_of("aaaaaaaaaaaaaaaa", "m0").is_some());
    assert!(!state.floors.contains_key("aaaaaaaaaaaaaaaa"));
    assert!(state.floors.contains_key(noisy));
    state.trim(now, 0);
    assert_eq!(state.entries.len(), 1, "unread within its time");
    state.trim(now + pending_ttl_ms(), 0);
    assert!(state.entries.is_empty());
}

#[test]
fn a_senders_clock_a_little_ahead_changes_no_order_and_far_ahead_is_refused() {
    let (desk, laptop) = acquainted();
    desk.send("bob@laptop", "note", "from the future", None);
    let good = desk.packet("laptop");
    let ahead = now_epoch_ms() + MAX_CLOCK_AHEAD_MS / 2;
    let stamped = |message: u64, packet: u64| {
        edited(&good, |p| {
            p["created_at_ms"] = json!(packet);
            p["messages"][0]["created_at_ms"] = json!(message);
        })
    };
    let packet = stamped(ahead, ahead);
    let first = laptop.import(&packet);
    assert!(first.complete(), "{first:?}");
    let local = first.messages[0].local_id.clone().expect("id");
    let ledger = laptop.state(LEDGER_FILE);
    assert_eq!(ledger["entries"][0]["created_at_ms"], json!(ahead));
    let shown = laptop.row(&local).expect("row").remote.expect("origin");
    assert!(
        shown.sent_at_ms <= now_epoch_ms(),
        "shown as no later than now"
    );

    // Read, forgotten, and offered again: it is too old, though its stamp is not here yet.
    ack_messages(laptop.repo(), &laptop.agent, std::slice::from_ref(&local)).expect("read");
    let mut state: LedgerState = read_state(&laptop.lanes(), LEDGER_FILE).expect("ledger");
    state.trim(now_epoch_ms(), 0);
    write_state(&laptop.lanes(), LEDGER_FILE, &state).expect("write");
    let again = laptop.import(&packet);
    assert_eq!(again.messages[0].outcome, "too_old", "{again:?}");

    // The same packet later is no newer sign of life, and an older one changes nothing.
    let seen = |host: &Host| host.state(REMOTE_PEERS_FILE)["hosts"][0]["last_seen_ms"].clone();
    let before = seen(&laptop);
    laptop.import(&packet);
    assert_eq!(seen(&laptop), before);
    assert!(!laptop.import(&stamped(ahead, ahead - 1)).peers_updated);

    let far = now_epoch_ms() + MAX_CLOCK_AHEAD_MS + 60_000;
    let refused = laptop.refuses(&stamped(ahead, far));
    assert!(refused.starts_with("packet_clock_ahead:"));
    let odd = edited(&good, |p| {
        p["messages"][0]["created_at_ms"] = json!(far);
        p["messages"][0]["msg_id"] = json!("far-ahead");
    });
    let report = laptop.import(&odd);
    assert_eq!(report.messages[0].outcome, "deferred", "{report:?}");
    assert!(report.messages[0].reason.is_some());
}

#[test]
fn a_message_in_a_packet_that_is_being_written_cannot_be_taken_back() {
    let (desk, laptop) = acquainted();
    let sent = desk.send("bob@laptop", "ask", "x", None);
    let withdraw = || withdraw_from_outbox(desk.repo(), &sent).expect("answers");
    let export = export_packet(desk.repo(), "laptop").expect("export");
    assert_eq!(withdraw(), Some(false), "the bytes may be on their way");
    assert_eq!(desk.outcome(&sent).delivery_outcome, "queued_for_export");
    // They never got out, so it can.
    forget_export(desk.repo(), &export).expect("forgotten");
    assert_eq!(withdraw(), Some(true));

    // This host stopped before it noted that the packet went out. The answer still counts.
    let sent = desk.send("bob@laptop", "ask", "y", None);
    let export = export_packet(desk.repo(), "laptop").expect("export");
    laptop.import(&export.bytes);
    desk.import(&laptop.packet("desk"));
    assert_eq!(desk.outcome(&sent).delivery_outcome, "received_by_host");
}

/// More packets may be in the making than a message remembers. The ones it no longer names still
/// hold it, so forgetting all the others must not make it look as if none did.
#[test]
fn a_packet_too_many_to_be_noted_still_holds_its_message() {
    let (desk, _laptop) = acquainted();
    let sent = desk.send("bob@laptop", "ask", "x", None);
    let exports: Vec<Export> = (0..=MAX_PACKETS_NOTED)
        .map(|_| export_packet(desk.repo(), "laptop").expect("export"))
        .collect();
    for export in &exports[1..] {
        forget_export(desk.repo(), export).expect("forgotten");
    }
    assert_eq!(
        withdraw_from_outbox(desk.repo(), &sent).ok(),
        Some(Some(false)),
        "the first packet may be on its way"
    );
    mark_exported(desk.repo(), &exports[0]).expect("recorded");
    assert_eq!(desk.outcome(&sent).delivery_outcome, "exported");
}

/// A packet can get lost after it was noted as written. What it said is said again, and with more
/// receipts than fit in one packet that must not always be the same ones.
#[test]
fn a_lost_receipt_is_repeated_however_many_there_are() {
    let (desk, laptop) = acquainted();
    let now = now_epoch_ms();
    let host = desk.id();
    let entries: Vec<Value> = (0..=MAX_PACKET_RECEIPTS as u64)
        .map(|n| {
            json!({
                "host_id": host, "msg_id": format!("m{n}"), "local_id": format!("rmt-m{n}"),
                "stage": "done", "from_peer": "claude:a", "kind": "note",
                "created_at_ms": now - 10_000 + n, "changed_at_ms": now - 10_000 + n,
                "read_at_ms": now - 10_000 + n,
            })
        })
        .collect();
    laptop.put(LEDGER_FILE, &json!({ "version": 1, "entries": entries }));
    let receipts = || -> Vec<String> {
        let packet: Value = serde_json::from_slice(&laptop.packet("desk")).expect("JSON");
        packet["receipts"]
            .as_array()
            .expect("receipts")
            .iter()
            .map(|r| r["msg_id"].as_str().expect("an id").to_string())
            .collect()
    };
    let first = receipts();
    assert_eq!(first.len(), MAX_PACKET_RECEIPTS);
    assert!(!first.contains(&"m0".to_string()), "the newest go first");
    let second = receipts();
    assert_eq!(second[0], "m0", "one not told yet leads");

    // The second packet never arrived.
    let later = [receipts(), receipts()].concat();
    assert!(later.contains(&"m0".to_string()), "{later:?}");
}

#[test]
fn a_label_two_hosts_have_names_neither_and_this_host_is_one_of_them() {
    let (desk, laptop) = acquainted();
    let packet = edited(&laptop.packet("desk"), |p| {
        p["from_host"]["label"] = json!("desk");
        p["created_at_ms"] = json!(now_epoch_ms());
    });
    let report = desk.import(&packet);
    let note = report.note.expect("the person is told");
    assert!(note.contains(&laptop.id()), "{note}");
    let refused = resolve_remote_target(desk.repo(), "bob@desk")
        .expect_err("refused")
        .into_message();
    assert!(refused.starts_with("ambiguous_host:"));
    assert!(refused.contains(&laptop.id()));
    // The address the registry gives is one that works.
    let (_, peers) = remote_registry(desk.repo()).expect("registry");
    assert_eq!(peers[0].address, format!("bob@{}", laptop.id()));
    assert!(resolve_remote_target(desk.repo(), &peers[0].address)
        .expect("resolves")
        .is_some());
    // A label only one has needs no word.
    assert_eq!(laptop.import(&desk.packet("laptop")).note, None);
}

#[test]
fn a_message_that_came_before_its_addressee_is_still_told_as_read() {
    let (desk, laptop) = acquainted();
    let sent = desk.send("bob@laptop", "note", "for the new one", None);
    let packet = edited(&desk.packet("laptop"), |p| {
        p["messages"][0]["to"] = json!("zed");
    });
    let report = laptop.import(&packet);
    assert_eq!(report.messages[0].outcome, "bus_only");
    let local = report.messages[0].local_id.clone().expect("id");
    let ids = std::slice::from_ref(&local);
    let read = |host: &Host| host.state(LEDGER_FILE)["entries"][0]["read_at_ms"].is_u64();
    ack_messages(laptop.repo(), &laptop.agent, ids).expect("somebody else");
    assert!(!read(&laptop));
    let (zed, _) = laptop.register("zed");
    ack_messages(laptop.repo(), &zed, ids).expect("read");
    assert!(read(&laptop));
    desk.import(&laptop.packet("desk"));
    assert_eq!(desk.outcome(&sent).delivery_outcome, "read_by_remote");
}

#[test]
fn finishing_a_stopped_import_keeps_what_was_known_of_the_message() {
    let (desk, laptop) = acquainted();
    desk.send("bob@laptop", "note", "once", None);
    let packet = desk.packet("laptop");
    let local = laptop.import(&packet).messages[0]
        .local_id
        .clone()
        .expect("id");
    ack_messages(laptop.repo(), &laptop.agent, std::slice::from_ref(&local)).expect("read");
    let stop = || {
        let mut ledger = laptop.state(LEDGER_FILE);
        ledger["entries"][0]["stage"] = json!("posted");
        laptop.put(LEDGER_FILE, &ledger);
    };
    let settled = || {
        let ledger = laptop.state(LEDGER_FILE);
        assert_eq!(ledger["entries"][0]["stage"], "done", "{ledger}");
        assert!(ledger["entries"][0]["read_at_ms"].is_u64(), "{ledger}");
    };
    // What the packet says of it now does not undo the row that was made.
    stop();
    let hostile = edited(&packet, |p| p["messages"][0]["kind"] = json!("result"));
    let resumed = laptop.import(&hostile);
    assert_eq!(
        resumed.messages[0].local_id.as_deref(),
        Some(local.as_str())
    );
    assert!(resumed.complete(), "{resumed:?}");
    settled();
    // Nor does the row going.
    stop();
    let mut bus = laptop.state(MESSAGES_FILE);
    bus["messages"] = json!([]);
    laptop.put(MESSAGES_FILE, &bus);
    let again = laptop.import(&packet);
    settled();
    // Its addressee has read it, so it is not made a second time.
    assert!(laptop.row(&local).is_none(), "{:?}", laptop.rows());
    assert_eq!(again.messages[0].outcome, "duplicate", "{again:?}");
    let back: Value = serde_json::from_slice(&laptop.packet("desk")).expect("JSON");
    assert_eq!(back["receipts"][0]["state"], "read", "{back}");
    // Two under one id in one packet: the first is the message.
    let twice = edited(&packet, |p| {
        let mut other = p["messages"][0].clone();
        p["messages"][0]["msg_id"] = json!("one-id");
        other["msg_id"] = json!("one-id");
        other["body"] = json!("another text");
        p["messages"].as_array_mut().expect("messages").push(other);
    });
    let report = laptop.import(&twice);
    assert!(report.messages[0].local_id.is_some(), "{report:?}");
    assert_eq!(report.messages[1].outcome, "refused", "{report:?}");
}

#[test]
fn a_cut_list_of_agents_says_so_and_loses_nobody_already_known() {
    let (desk, laptop) = acquainted();
    // The other host has more agents than one packet lists.
    let full = edited(&desk.packet("laptop"), |p| {
        let one = p["peers"][0].clone();
        let peers: Vec<Value> = (0..MAX_PACKET_PEERS)
            .map(|n| {
                let mut peer = one.clone();
                peer["peer_id"] = json!(format!("claude:n{n}"));
                peer["callsign"] = json!(format!("agent-{n}"));
                peer
            })
            .collect();
        p["peers"] = json!(peers);
        p["peers_truncated"] = json!(true);
        p["created_at_ms"] = json!(now_epoch_ms());
    });
    assert!(laptop.import(&full).peers_updated);
    // `ada` was in the packet before, and may well be there still.
    assert!(resolve_remote_target(laptop.repo(), "ada@desk")
        .expect("resolves")
        .is_some());
    let why = resolve_remote_target(laptop.repo(), "nobody@desk")
        .expect_err("refused")
        .into_message();
    assert!(why.starts_with("remote_peer_not_found:"));
    assert!(why.contains("more agents than a packet lists"));
    // A whole list is the whole truth.
    let whole = edited(&full, |p| {
        p["peers_truncated"] = json!(false);
        p["created_at_ms"] = json!(now_epoch_ms() + 1);
    });
    laptop.import(&whole);
    assert!(resolve_remote_target(laptop.repo(), "ada@desk").is_err());
}

#[test]
fn an_export_lists_first_who_the_other_host_is_writing_with() {
    let (desk, laptop) = acquainted();
    laptop.send("ada@desk", "note", "hi", None);
    desk.import(&laptop.packet("desk"));
    // `ada` sorts last among more agents than fit.
    let mut peers = desk.state(super::super::PEERS_FILE);
    let one = peers["peers"][0].clone();
    let list = peers["peers"].as_array_mut().expect("peers");
    for n in 0..MAX_PACKET_PEERS + 3 {
        let mut peer = one.clone();
        let session = uuid_v4();
        peer["peer_id"] = json!(format!("claude:{session}"));
        peer["provider_session_id"] = json!(session);
        peer["callsign"] = json!(format!("agent-{n}"));
        list.insert(0, peer);
    }
    desk.put(super::super::PEERS_FILE, &peers);
    let export = export_packet(desk.repo(), "laptop").expect("export");
    assert_eq!(export.report.peers, MAX_PACKET_PEERS);
    assert_eq!(export.report.peers_left, 4);
    let packet: Value = serde_json::from_slice(&export.bytes).expect("JSON");
    assert_eq!(packet["peers_truncated"], json!(true));
    assert!(packet["peers"]
        .as_array()
        .expect("peers")
        .iter()
        .any(|p| p["peer_id"] == json!(desk.agent)));
}

#[test]
fn a_repeated_msg_id_answers_for_its_own_addressee_only() {
    let (desk, laptop) = acquainted();
    laptop.register("carol");
    desk.import(&laptop.packet("desk"));
    let sent = desk.send("bob@laptop", "note", "for bob", None);
    let row = desk.row(&sent).expect("a row");
    let queue = |name: &str| {
        let target = resolve_remote_target(desk.repo(), name)
            .expect("resolves")
            .expect("a remote address");
        queue_for_export(desk.repo(), &target, &row, None)
    };
    assert_eq!(queue("bob@laptop").expect("a repeat").msg_id, sent);
    let refused = queue("carol@laptop").expect_err("it went to bob");
    assert!(refused.message().starts_with("msg_id_used"));
    assert_eq!(outbox_states(desk.repo()).expect("outbox").len(), 1);
}

#[test]
fn a_repeat_of_a_message_no_longer_offered_says_so() {
    let (desk, _laptop) = acquainted();
    let sent = desk.send("bob@laptop", "note", "a month ago", None);
    desk.packet("laptop");
    let target = resolve_remote_target(desk.repo(), "bob@laptop")
        .expect("resolves")
        .expect("a remote address");
    let row = desk.row(&sent).expect("a row");
    let repeat = || queue_for_export(desk.repo(), &target, &row, None).expect("a repeat");
    assert_eq!(repeat().delivery_outcome, "exported");

    let mut outbox = desk.state(OUTBOX_FILE);
    outbox["entries"][0]["message"]["created_at_ms"] = json!(now_epoch_ms() - MESSAGE_LIFETIME_MS);
    desk.put(OUTBOX_FILE, &outbox);
    assert_eq!(repeat().delivery_outcome, "export_unanswered");

    // The oldest answered entry of a full outbox is the next to go, and not before its repeat.
    outbox["entries"][0]["stage"] = json!("read");
    let oldest = outbox["entries"][0].clone();
    let entries = outbox["entries"].as_array_mut().expect("entries");
    for n in 0..MAX_OUTBOX_ENTRIES {
        let mut later = oldest.clone();
        later["queued_at_ms"] = json!(now_epoch_ms());
        later["message"]["msg_id"] = json!(format!("later-{n}"));
        entries.push(later);
    }
    desk.put(OUTBOX_FILE, &outbox);
    assert_eq!(repeat().delivery_outcome, "read_by_remote");
}

/// An import held up between its row and the mailbox, while another took the same message in, the
/// addressee read it and the mailbox forgot it.
#[test]
fn an_import_that_was_held_up_does_not_deposit_what_was_read_meanwhile() {
    let (desk, laptop) = acquainted();
    desk.send("bob@laptop", "note", "once", None);
    let mut report = laptop.import(&desk.packet("laptop"));
    let local = report.messages[0].local_id.clone().expect("id");
    let unread = laptop.row(&local).expect("a row");
    assert!(unread.read_by.is_empty());
    let peer = crate::engine::agent_bus::list_reconciled_peers(laptop.repo())
        .expect("peers")
        .into_iter()
        .find(|p| p.record.peer_id == laptop.agent)
        .expect("the addressee")
        .record;
    let held_up = [(0, Box::new(peer), unread)];
    let forget = || {
        Mailbox::at_default()
            .expect("mailbox")
            .withdraw_pending(&laptop.session, &local)
            .expect("taken out")
    };
    let mut resume = || {
        report.messages[0].outcome = "bus_only".into();
        finish_import(&laptop.lanes(), laptop.dir.path(), &held_up, &mut report).expect("ends");
        (
            report.messages[0].outcome.clone(),
            laptop.envelope_status(&local),
        )
    };
    let posted_again = || {
        let mut ledger = laptop.state(LEDGER_FILE);
        ledger["entries"][0]["stage"] = json!("posted");
        laptop.put(LEDGER_FILE, &ledger);
    };
    assert!(forget());

    // The other import stopped before it said "done", and nobody has read the message: this one
    // still delivers it.
    posted_again();
    assert_eq!(resume(), ("mailbox".to_string(), Delivery::Pending));
    assert_eq!(laptop.state(LEDGER_FILE)["entries"][0]["stage"], "done");
    assert!(forget());
    // It is done, so whether it was read is no longer this import's question.
    assert_eq!(resume(), ("duplicate".to_string(), Delivery::Absent));

    ack_messages(laptop.repo(), &laptop.agent, std::slice::from_ref(&local)).expect("read");
    posted_again();
    assert_eq!(resume().1, Delivery::Absent);
    assert_eq!(laptop.state(LEDGER_FILE)["entries"][0]["stage"], "done");
}

#[test]
fn a_message_whose_row_is_gone_still_says_what_it_answers() {
    let (desk, laptop) = acquainted();
    let asked = desk.send("bob@laptop", "ask", "which port?", None);
    let there = laptop.import(&desk.packet("laptop")).messages[0]
        .local_id
        .clone()
        .expect("id");
    let from = laptop.row(&there).expect("a row").from_agent;
    laptop.send(&from, "reply", "8080", Some(&there));
    let here = desk.import(&laptop.packet("desk")).messages[0]
        .local_id
        .clone()
        .expect("id");
    let sender = desk.row(&here).expect("a row").from_agent;

    let mut bus = desk.state(MESSAGES_FILE);
    bus["messages"] = json!([]);
    desk.put(MESSAGES_FILE, &bus);
    let origin = || imported_origin(desk.repo(), &here, &sender).expect("the ledger knows it");
    assert_eq!(origin().in_reply_to.as_deref(), Some(asked.as_str()));

    // An entry an earlier build wrote does not have it, and is still read.
    let mut ledger = desk.state(LEDGER_FILE);
    ledger["entries"][0]
        .as_object_mut()
        .expect("an entry")
        .remove("in_reply_to");
    desk.put(LEDGER_FILE, &ledger);
    assert_eq!(origin().in_reply_to, None);
}

/// Its messages carry that job, so the other clone lists it there too.
#[test]
fn an_agent_that_named_only_its_task_is_on_that_job_in_the_other_clone() {
    let (desk, _laptop) = acquainted();
    let mut peers = desk.state(super::super::PEERS_FILE);
    peers["peers"][0]["job_id"] = Value::Null;
    peers["peers"][0]["current_task_id"] = json!("T-7");
    desk.put(super::super::PEERS_FILE, &peers);
    let packet: Value = serde_json::from_slice(&desk.packet("laptop")).expect("JSON");
    assert_eq!(packet["peers"][0]["job_id"], "T-7");
}
