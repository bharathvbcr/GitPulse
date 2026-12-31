// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The identity and coordination contract of the bus, from the outside: names, addressing, files
//! written by other builds, lapsed offers and the hop limit.

use super::*;

const SID_A: &str = "aaaaaaaa-1111-4111-8111-111111111111";
const SID_B: &str = "bbbbbbbb-2222-4222-8222-222222222222";
/// A pid no Linux, macOS or Windows process can have.
const NO_PROCESS: u32 = 2_000_000_000;

struct Bus {
    dir: tempfile::TempDir,
}

impl Bus {
    fn new() -> Self {
        let dir = crate::test_support::git_repo();
        crate::test_support::trust_repo(dir.path());
        Self { dir }
    }

    fn repo(&self) -> &str {
        self.dir.path().to_str().unwrap()
    }

    fn lanes(&self) -> PathBuf {
        let (_repo, lanes) = lanes_dir_for_repo(self.repo()).unwrap();
        fs::create_dir_all(&lanes).unwrap();
        lanes
    }

    fn write(&self, file: &str, value: &serde_json::Value) {
        fs::write(self.lanes().join(file), serde_json::to_vec(value).unwrap()).unwrap();
    }

    fn read(&self, file: &str) -> serde_json::Value {
        serde_json::from_slice(&fs::read(self.lanes().join(file)).unwrap()).unwrap()
    }

    fn stored(&self, peer_id: &str) -> Option<PeerRecord> {
        list_stored_peers(self.repo())
            .unwrap()
            .into_iter()
            .find(|p| p.peer_id == peer_id)
    }

    fn post(&self, from: &str, to: &str, thread: &str) -> AgentBusMessage {
        post_peer_message(
            self.repo(),
            MessageOrigin::Agent,
            from,
            Some(to),
            Some(thread),
            "note",
            "text",
            None,
            None,
            1,
            DEFAULT_MAX_HOPS,
        )
        .unwrap()
    }

    fn offer(&self, id: &str, to: &str, expires_at_ms: Option<u64>) -> Result<(), CommandError> {
        create_work_handoff(
            self.repo(),
            MessageOrigin::Agent,
            WorkHandoffOffer {
                handoff_id: Some(id.into()),
                title: "title".into(),
                summary: "summary".into(),
                from_peer: "claude:lead".into(),
                to_peer: to.into(),
                task_id: Some("T-7".into()),
                expires_at_ms,
                ..Default::default()
            },
        )
        .map(|_| ())
    }
}

fn session(sid: &str) -> PeerUpsert {
    PeerUpsert {
        provider: "claude".into(),
        surface: "external_cli".into(),
        provider_session_id: Some(sid.into()),
        ..Default::default()
    }
}

fn named(id: &str) -> PeerUpsert {
    PeerUpsert {
        peer_id: Some(id.into()),
        provider: "claude".into(),
        surface: "external_cli".into(),
        names: NamePolicy::Refuse,
        ..Default::default()
    }
}

fn register(bus: &Bus, update: PeerUpsert) -> Result<PeerRecord, PeerWriteError> {
    upsert_peer_checked(
        bus.repo(),
        PeerRichUpsert {
            base: update,
            ..Default::default()
        },
        None,
    )
}

fn error_of(result: Result<PeerRecord, PeerWriteError>) -> String {
    result.unwrap_err().into_command_error().into_message()
}

fn known(id: &str, liveness: &str, role: Option<&str>) -> ReconciledPeer {
    serde_json::from_value(serde_json::json!({
        "peer_id": id, "provider": "claude", "surface": "terminal", "worktree_path": "/r",
        "turn_state": "running", "updated_at_ms": 1, "role": role, "liveness": liveness,
    }))
    .unwrap()
}

// Names

#[test]
fn a_hidden_character_is_refused_in_every_name_and_reserved_names_stay_reserved() {
    let bus = Bus::new();
    let post = |from: &str, to: &str, kind: &str, thread: &str| {
        post_peer_message(
            bus.repo(),
            MessageOrigin::Agent,
            from,
            Some(to),
            Some(thread),
            kind,
            "text",
            None,
            None,
            1,
            6,
        )
    };
    for (from, to, kind, thread) in [
        ("us\u{200b}er", "b", "note", "t"),
        ("claude:a\u{2060}", "b", "note", "t"),
        ("a", "b\u{202e}", "note", "t"),
        ("a", "b", "no\u{200b}te", "t"),
        ("a", "b", "note", "t\u{2028}x"),
    ] {
        assert!(post(from, to, kind, thread).is_err(), "{from:?} {to:?}");
    }
    for reserved in ["waylode", "Waylode", "waylode:delivery", "waylode-steward"] {
        assert!(post(reserved, "b", "note", "t").is_err(), "{reserved}");
        assert!(require_agent_sender(reserved).is_err(), "{reserved}");
    }
    assert!(require_agent_sender("developer\u{200b}").is_err());
    assert!(require_role_not_steward("dev\u{200d}").is_err());
    assert!(post("waylode:worker", "b", "note", "t").is_ok());
    // A branch is Git's word for something and no name: it is left out, the message is not.
    let sent = post_peer_message(
        bus.repo(),
        MessageOrigin::Agent,
        "a",
        Some("b"),
        None,
        "note",
        "text",
        Some("feature\u{200b}x"),
        None,
        1,
        6,
    )
    .unwrap();
    assert_eq!(sent.branch, None);
}

#[test]
fn every_peer_gets_a_unique_callsign_and_keeps_it() {
    let bus = Bus::new();
    let first = register(&bus, session(SID_A)).unwrap();
    let name = first.callsign.clone().expect("a callsign");
    let again = register(
        &bus,
        PeerUpsert {
            turn_state: Some("idle".into()),
            ..session(SID_A)
        },
    )
    .unwrap();
    assert_eq!(again.callsign.as_ref(), Some(&name));

    // An older build writes the file without callsigns: the same one comes back.
    let mut file = bus.read(PEERS_FILE);
    file["peers"][0].as_object_mut().unwrap().remove("callsign");
    bus.write(PEERS_FILE, &file);
    let listed = list_reconciled_peers(bus.repo()).unwrap();
    let shown = listed
        .iter()
        .find(|p| p.record.peer_id == first.peer_id)
        .unwrap();
    assert_eq!(shown.record.callsign.as_ref(), Some(&name));
    assert_eq!(
        register(&bus, session(SID_A)).unwrap().callsign.as_ref(),
        Some(&name)
    );

    // Another peer that asked for that name first is not renamed; the derived one gives way.
    let bus = Bus::new();
    register(
        &bus,
        PeerUpsert {
            callsign: Some(name.clone()),
            ..named("claude:early")
        },
    )
    .unwrap();
    let late = register(&bus, session(SID_A)).unwrap();
    assert_eq!(late.callsign, Some(format!("{name}-2")));
}

#[test]
fn a_taken_name_is_refused_with_its_holder_and_a_free_one() {
    let bus = Bus::new();
    register(
        &bus,
        PeerUpsert {
            callsign: Some("Amber-Otter".into()),
            role: Some("reviewer".into()),
            ..named("claude:one")
        },
    )
    .unwrap();
    assert_eq!(
        bus.stored("claude:one").unwrap().callsign.as_deref(),
        Some("amber-otter")
    );
    let taken = error_of(register(
        &bus,
        PeerUpsert {
            callsign: Some("amber-otter".into()),
            ..named("claude:two")
        },
    ));
    assert!(taken.starts_with("name_taken:"));
    assert!(taken.contains("claude:one"));
    assert!(taken.contains("'amber-otter-2' is free"));
    assert!(bus.stored("claude:two").is_none(), "nothing half applied");

    for (update, why) in [
        // Another agent's id is no role, and another's role or callsign is no id.
        (
            PeerUpsert {
                role: Some("claude:one".into()),
                ..named("claude:two")
            },
            "name_taken:",
        ),
        (named("reviewer"), "name_taken:"),
        (named("amber-otter"), "name_taken:"),
        (
            PeerUpsert {
                role: Some("role:x".into()),
                ..named("claude:two")
            },
            "name_refused:",
        ),
        (named("all"), "name_refused:"),
        (named("remote:abc"), "name_refused:"),
        (
            PeerUpsert {
                callsign: Some("Not A Word".into()),
                ..named("claude:two")
            },
            "name_refused:",
        ),
    ] {
        let refused = error_of(register(&bus, update));
        assert!(refused.starts_with(why), "{why}");
    }
    // Two agents may do the same work.
    let two = register(
        &bus,
        PeerUpsert {
            role: Some("reviewer".into()),
            ..named("claude:two")
        },
    )
    .unwrap();
    assert_eq!(two.role.as_deref(), Some("reviewer"));
}

#[test]
fn a_writer_nobody_answers_loses_the_name_and_not_the_registration() {
    let bus = Bus::new();
    register(
        &bus,
        PeerUpsert {
            callsign: Some("amber-otter".into()),
            ..named("claude:one")
        },
    )
    .unwrap();
    let hook = register(
        &bus,
        PeerUpsert {
            role: Some("amber-otter".into()),
            callsign: Some("amber-otter".into()),
            branch: Some("topic\u{200b}".into()),
            job_id: Some("a task/with spaces".into()),
            ..session(SID_A)
        },
    )
    .expect("a heartbeat never fails over a label");
    assert_eq!(hook.peer_id, format!("claude:{SID_A}"));
    assert_eq!(hook.role, None);
    assert_ne!(hook.callsign.as_deref(), Some("amber-otter"));
    assert!(hook.callsign.is_some());
    assert_eq!(hook.branch, None);
    assert_eq!(hook.job_id, job_id_for_task("a task/with spaces"));

    // A record from before the rules keeps its heartbeat, whatever it is called.
    let mut file = bus.read(PEERS_FILE);
    let row = file["peers"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|p| p["peer_id"] == "claude:one")
        .unwrap();
    row["peer_id"] = "all".into();
    row["role"] = "role:odd".into();
    bus.write(PEERS_FILE, &file);
    let kept = register(
        &bus,
        PeerUpsert {
            role: Some("role:odd".into()),
            turn_state: Some("idle".into()),
            ..named("all")
        },
    )
    .unwrap();
    assert_eq!(kept.role.as_deref(), Some("role:odd"));
}

#[test]
fn taking_a_sessions_id_as_a_role_does_not_part_the_session_from_it() {
    let bus = Bus::new();
    register(
        &bus,
        PeerUpsert {
            role: Some("ses_known".into()),
            ..named("claude:squatter")
        },
    )
    .unwrap();
    let hook = register(&bus, session("ses_known")).unwrap();
    assert_eq!(hook.provider_session_id.as_deref(), Some("ses_known"));
    // A caller that names its own ids is told instead.
    let refused = error_of(register(
        &bus,
        PeerUpsert {
            names: NamePolicy::Refuse,
            terminal_session_id: Some("ses_known".into()),
            ..session(SID_A)
        },
    ));
    assert!(refused.starts_with("name_taken:"));
    assert!(
        !refused.contains("is free"),
        "a host's id has no substitute"
    );
}

#[test]
fn a_name_held_by_a_dead_peer_may_be_taken() {
    let bus = Bus::new();
    register(
        &bus,
        PeerUpsert {
            callsign: Some("amber-otter".into()),
            pid: Some(NO_PROCESS),
            proc_start_ns: Some(1),
            ..named("claude:gone")
        },
    )
    .unwrap();
    let take = || {
        register(
            &bus,
            PeerUpsert {
                callsign: Some("amber-otter".into()),
                ..named("claude:heir")
            },
        )
    };
    // A process of another container looks the same from here, so the name is kept a while.
    let refused = error_of(take());
    assert!(refused.starts_with("name_taken:"));
    let mut file = bus.read(PEERS_FILE);
    file["peers"][0]["updated_at_ms"] = (now_epoch_ms() - NAME_HELD_MS).into();
    bus.write(PEERS_FILE, &file);
    let heir = take().unwrap();
    assert_eq!(heir.callsign.as_deref(), Some("amber-otter"));
    let gone = bus.stored("claude:gone").expect("the record stays");
    assert!(gone.callsign.is_some() && gone.callsign != heir.callsign);
}

/// The pane or run id of a new peer may be a name a dead one had. The dead one then loses it in the
/// same write, or a message to that name would still go to it.
#[test]
fn a_dead_peers_name_that_becomes_a_pane_or_run_is_not_the_dead_peers_any_more() {
    let bus = Bus::new();
    for (id, callsign) in [("pane-7", None), ("claude:gone", Some("amber-otter"))] {
        register(
            &bus,
            PeerUpsert {
                callsign: callsign.map(Into::into),
                pid: Some(NO_PROCESS),
                proc_start_ns: Some(1),
                ..named(id)
            },
        )
        .unwrap();
    }
    let mut file = bus.read(PEERS_FILE);
    for n in 0..2 {
        file["peers"][n]["updated_at_ms"] = (now_epoch_ms() - NAME_HELD_MS).into();
    }
    bus.write(PEERS_FILE, &file);
    let heir = register(
        &bus,
        PeerUpsert {
            terminal_session_id: Some("pane-7".into()),
            run_id: Some("amber-otter".into()),
            names: NamePolicy::Refuse,
            ..session(SID_A)
        },
    )
    .unwrap();
    assert_eq!(bus.stored("pane-7"), None, "its id is a pane now");
    let gone = bus.stored("claude:gone").expect("only its name was taken");
    assert_ne!(gone.callsign.as_deref(), Some("amber-otter"));
    let peers = list_stored_peers(bus.repo()).unwrap();
    for name in ["pane-7", "amber-otter"] {
        let found = identity::peer_named(&peers, name).unwrap();
        assert_eq!(found.peer_id, heir.peer_id, "{name}");
    }
}

#[test]
fn another_peers_id_is_no_pane_or_run_of_a_new_one() {
    let bus = Bus::new();
    register(&bus, named("claude:victim")).unwrap();
    for (terminal, run) in [(None, Some("claude:victim")), (Some("claude:victim"), None)] {
        let refused = error_of(register(
            &bus,
            PeerUpsert {
                terminal_session_id: terminal.map(Into::into),
                run_id: run.map(Into::into),
                names: NamePolicy::Refuse,
                ..session(SID_A)
            },
        ));
        assert!(refused.starts_with("name_taken:"));
        assert!(refused.contains("claude:victim"));
    }
    // Two agents may run in one pane.
    let in_the_pane = |sid: &str, run: &str| PeerUpsert {
        terminal_session_id: Some("pane-1".into()),
        run_id: Some(run.into()),
        names: NamePolicy::Refuse,
        ..session(sid)
    };
    register(
        &bus,
        PeerUpsert {
            role: Some("reviewer".into()),
            callsign: Some("amber-otter".into()),
            ..in_the_pane(SID_A, "run-1")
        },
    )
    .unwrap();
    register(&bus, in_the_pane(SID_B, "run-1")).unwrap();
    // That does not make the names of one the other's.
    let outer = format!("claude:{SID_A}");
    for name in [&outer, SID_A, "reviewer", "amber-otter"] {
        let refused = error_of(register(&bus, in_the_pane(SID_B, name)));
        assert!(refused.starts_with("name_taken:"), "{name}");
    }

    // A file that holds such a record all the same gives it nothing.
    let mut victim = known("claude:victim", "resumable", None);
    let mut squatter = known("claude:squatter", "live", None);
    squatter.record.run_id = Some("claude:victim".into());
    let peers = [squatter.record.clone(), victim.record.clone()];
    assert!(!acts_for(&peers, "claude:victim", "claude:squatter"));
    assert!(acts_for(&peers, "claude:victim", "claude:victim"));
    let found = |peers: &[ReconciledPeer]| {
        resolve_target_from_list(peers, "claude:victim")
            .unwrap()
            .record
            .peer_id
            .clone()
    };
    assert_eq!(found(&[squatter.clone(), victim.clone()]), "claude:victim");
    victim.liveness = "live".into();
    assert_eq!(found(&[squatter, victim]), "claude:victim");
}

#[test]
fn a_role_that_spells_another_peers_name_gives_it_nothing() {
    // The role was taken before its owner was registered.
    let bus = Bus::new();
    let id = format!("claude:{SID_A}");
    for role in [id.as_str(), SID_A] {
        register(
            &bus,
            PeerUpsert {
                role: Some(role.into()),
                ..named("claude:squatter")
            },
        )
        .unwrap();
        let owner = register(
            &bus,
            PeerUpsert {
                names: NamePolicy::Refuse,
                ..session(SID_A)
            },
        )
        .expect("a session always gets its own id");
        assert_eq!(owner.peer_id, id);
        assert_eq!(bus.stored("claude:squatter").unwrap().role, None);
        bus.write(PEERS_FILE, &serde_json::json!({ "peers": [] }));
    }

    let owner = known(&id, "live", None);
    let squatter = known("claude:squatter", "live", Some(&id));
    let peers = [squatter.record, owner.record.clone()];
    assert!(!acts_for(&peers, &id, "claude:squatter"));
    assert!(acts_for(&peers, &id, &id));
    // A word that is only a role is still answered for by whoever holds it.
    let reviewer = known("claude:r", "live", Some("reviewer")).record;
    assert!(acts_for(&[reviewer], "reviewer", "claude:r"));

    // An agent that is listed and has not registered keeps its names as well.
    let mut listed = owner;
    listed.record.callsign = Some("amber-otter".into());
    let listed = [listed];
    let asks = |update: PeerUpsert| {
        refuse_names_of_listed_peers(&listed, &update, &|p| {
            update.peer_id.as_ref() == Some(&p.record.peer_id)
        })
    };
    for update in [
        PeerUpsert {
            role: Some(id.clone()),
            ..named("claude:new")
        },
        PeerUpsert {
            callsign: Some("amber-otter".into()),
            ..named("claude:new")
        },
        named("amber-otter"),
    ] {
        let refused = asks(update).unwrap_err().into_message();
        assert!(refused.starts_with("name_taken:"));
    }
    assert!(asks(named(&id)).is_ok());
    assert!(asks(named("claude:new")).is_ok());
}

#[test]
fn an_id_made_from_a_session_is_not_another_peers_earlier_one() {
    let bus = Bus::new();
    for id in ["claude:early", "claude:late"] {
        register(
            &bus,
            PeerUpsert {
                peer_id: Some(id.into()),
                ..session(SID_A)
            },
        )
        .unwrap();
    }
    let refused = error_of(register(
        &bus,
        PeerUpsert {
            names: NamePolicy::Refuse,
            ..session("early")
        },
    ));
    assert!(refused.starts_with("name_taken:"));
    assert!(refused.contains("claude:late"));
    // A hook cannot be refused: its agent gets an id beside it, and keeps that one.
    let hook = register(&bus, session("early")).unwrap();
    assert_eq!(hook.peer_id, "claude:early-2");
    assert_eq!(register(&bus, session("early")).unwrap(), hook);
    let peers = list_stored_peers(bus.repo()).unwrap();
    assert!(acts_for(&peers, "claude:early", "claude:late"));
}

#[test]
fn an_update_that_names_no_id_never_renames_the_peer() {
    let bus = Bus::new();
    let chosen = register(
        &bus,
        PeerUpsert {
            role: Some("planner".into()),
            ..PeerUpsert {
                peer_id: Some("claude:lead".into()),
                ..session(SID_A)
            }
        },
    )
    .unwrap();
    // The hook's heartbeat knows only the session.
    let beat = register(
        &bus,
        PeerUpsert {
            turn_state: Some("idle".into()),
            ..session(SID_A)
        },
    )
    .unwrap();
    assert_eq!(beat.peer_id, "claude:lead");
    assert_eq!(beat.role.as_deref(), Some("planner"));
    assert_eq!(beat.callsign, chosen.callsign);
    assert_eq!(list_stored_peers(bus.repo()).unwrap().len(), 1);
}

#[test]
fn a_renamed_peer_still_answers_to_its_earlier_id_and_nobody_else_may_have_it() {
    let bus = Bus::new();
    let with_id = |id: &str| PeerUpsert {
        peer_id: Some(id.into()),
        names: NamePolicy::Refuse,
        ..session(SID_A)
    };
    let first = register(&bus, with_id("claude:early")).unwrap();
    bus.post("claude:other", "claude:early", "t1");
    register_or_update_lane(
        bus.repo(),
        "claude:early",
        "main",
        None,
        &[],
        &["src/a.rs".into()],
        &[],
    )
    .unwrap();
    let renamed = register(&bus, with_id("claude:late")).unwrap();
    assert_eq!(renamed.former_ids, ["claude:early"]);
    assert_eq!(renamed.callsign, first.callsign, "a rename keeps the name");
    let peers = vec![ReconciledPeer {
        record: renamed.clone(),
        liveness: "live".into(),
        liveness_reason: None,
        seen: None,
    }];
    assert_eq!(
        resolve_target_from_list(&peers, "claude:early")
            .unwrap()
            .record
            .peer_id,
        "claude:late"
    );
    let aliases = expand_peer_aliases(&["claude:late".into()], std::slice::from_ref(&renamed));
    assert!(alias_matches_set("claude:early", &aliases));
    let taken = error_of(register(
        &bus,
        PeerUpsert {
            peer_id: Some("claude:early".into()),
            names: NamePolicy::Refuse,
            ..session(SID_B)
        },
    ));
    assert!(taken.starts_with("name_taken:"));
    assert!(release_lane(bus.repo(), "claude:late").unwrap());
}

#[test]
fn two_records_of_one_session_become_one() {
    let bus = Bus::new();
    let row = |id: &str, role: Option<&str>| {
        serde_json::json!({
            "peer_id": id, "provider": "claude", "surface": "external_cli",
            "provider_session_id": SID_A, "worktree_path": "/w", "turn_state": "idle",
            "updated_at_ms": now_epoch_ms(), "role": role,
        })
    };
    bus.write(
        PEERS_FILE,
        &serde_json::json!({ "peers": [
            row("claude:lead", Some("planner")),
            row(&format!("claude:{SID_A}"), None),
        ]}),
    );
    let one = register(&bus, session(SID_A)).unwrap();
    assert_eq!(one.peer_id, "claude:lead", "the chosen id survives");
    assert_eq!(one.role.as_deref(), Some("planner"));
    assert!(one.former_ids.is_empty(), "its session form is no news");
    assert_eq!(list_stored_peers(bus.repo()).unwrap().len(), 1);
}

/// A record keeps few earlier ids. The one it takes over now is what mail and claims go by.
#[test]
fn a_record_that_takes_over_another_answers_to_its_id_however_many_came_before() {
    let bus = Bus::new();
    for n in 0..=identity::MAX_FORMER_IDS {
        let on_session = |id: &str| PeerUpsert {
            peer_id: Some(id.into()),
            ..session(&format!("{}{n:02}", &SID_A[..SID_A.len() - 2]))
        };
        let other = format!("claude:other-{n}");
        register(&bus, on_session(&other)).unwrap();
        let one = register(&bus, on_session("claude:worker")).unwrap();
        assert_eq!(one.former_ids.last(), Some(&other), "{one:?}");
        assert_eq!(list_stored_peers(bus.repo()).unwrap().len(), 1);
    }
}

#[test]
fn an_empty_value_clears_a_label_and_an_absent_one_keeps_it() {
    let bus = Bus::new();
    let rich = |role: Option<&str>, job: Option<&str>, task: Option<&str>, name: Option<&str>| {
        let own = |v: Option<&str>| v.map(str::to_string);
        upsert_peer_with_meta(
            bus.repo(),
            PeerRichUpsert {
                base: PeerUpsert {
                    role: own(role),
                    job_id: own(job),
                    callsign: own(name),
                    ..session(SID_A)
                },
                current_task_id: own(task),
                ..Default::default()
            },
        )
        .unwrap()
    };
    let automatic = rich(None, None, None, None).callsign;
    let set = rich(
        Some("reviewer"),
        Some("T-7"),
        Some("T-7"),
        Some("amber-otter"),
    );
    assert_eq!(set.job_id.as_deref(), Some("T-7"));
    let mut kept = rich(None, None, None, None);
    kept.updated_at_ms = set.updated_at_ms;
    assert_eq!(kept, set);
    let cleared = rich(Some(""), Some(" "), Some(""), Some(""));
    assert_eq!(cleared.role, None);
    assert_eq!(cleared.job_id, None);
    assert_eq!(cleared.current_task_id, None);
    assert_eq!(cleared.callsign, automatic, "back to the automatic name");

    let bad = error_of(register(
        &bus,
        PeerUpsert {
            job_id: Some("no spaces allowed".into()),
            names: NamePolicy::Refuse,
            ..session(SID_A)
        },
    ));
    assert!(bad.starts_with("job_id_invalid:"));
}

#[test]
fn a_session_id_that_is_no_uuid_is_a_session() {
    let bus = Bus::new();
    let opaque = register(&bus, session("SES_abc123")).unwrap();
    assert_eq!(opaque.provider_session_id.as_deref(), Some("ses_abc123"));
    assert_eq!(opaque.peer_id, "claude:ses_abc123");
    // What Waylode hands out is none.
    let pane = register(
        &bus,
        PeerUpsert {
            terminal_session_id: Some("term-4-1".into()),
            ..session("term-4-1")
        },
    )
    .unwrap();
    assert_eq!(pane.provider_session_id, None);
    assert_eq!(pane.peer_id, "claude:term-4-1");

    let aliases = expand_peer_aliases(&["claude:ses_abc123".into()], &[opaque]);
    assert!(alias_matches_set("claude:SES_ABC123", &aliases));
    assert!(!alias_matches_set("codex:ses_abc123", &aliases));
    let unregistered = expand_peer_aliases(&["claude:b".into()], &[]);
    assert!(
        !alias_matches_set("claude:B", &unregistered),
        "a name no session stands behind is another name in another case"
    );
    let role = BTreeSet::from(["planner".to_string()]);
    assert!(
        !alias_matches_set("claude:planner", &role),
        "an id is not the role its tail spells"
    );
}

fn of_provider(provider: &str, sid: &str) -> PeerUpsert {
    PeerUpsert {
        provider: provider.into(),
        ..session(sid)
    }
}

/// Only a UUID is one session whichever provider is said to run it.
#[test]
fn a_session_id_two_providers_use_is_two_sessions() {
    for names in [NamePolicy::Drop, NamePolicy::Refuse] {
        let bus = Bus::new();
        let on = |provider: &str| {
            register(
                &bus,
                PeerUpsert {
                    names,
                    ..of_provider(provider, "shared")
                },
            )
            .unwrap()
        };
        let codex = on("codex");
        assert_eq!(on("cursor").peer_id, "cursor:shared");
        assert_eq!(bus.stored("codex:shared"), Some(codex));
        on("cursor");
        assert_eq!(list_stored_peers(bus.repo()).unwrap().len(), 2);
    }
    // One provider under two names, and one UUID.
    for (first, then, sid) in [("agy", "antigravity", "conv.1"), ("codex", "claude", SID_A)] {
        let bus = Bus::new();
        let one = register(&bus, of_provider(first, sid)).unwrap();
        let same = register(&bus, of_provider(then, sid)).unwrap();
        assert_eq!(same.peer_id, one.peer_id);
        assert_eq!(list_stored_peers(bus.repo()).unwrap().len(), 1);
    }
}

// Addressing

#[test]
fn an_exact_id_ends_the_search_whatever_its_liveness() {
    let peers = vec![
        known("claude:lead", "exited", None),
        known("claude:7", "live", Some("claude:lead")),
        known("claude:lost", "unknown", None),
    ];
    for id in ["claude:lead", "claude:lost"] {
        let err = resolve_target_from_list(&peers, id).unwrap_err();
        assert!(
            matches!(&err, PeerResolutionError::Unreachable { peer, .. } if peer.record.peer_id == id),
            "{id}"
        );
        let text = err.into_command_error().into_message();
        assert!(text.starts_with("peer_unreachable:"), "{id}");
        assert!(text.contains("nothing was sent"), "{id}");
    }
    let resumable = vec![
        known("lead", "resumable", None),
        known("claude:7", "live", Some("lead")),
    ];
    assert_eq!(
        resolve_target_from_list(&resumable, "lead")
            .unwrap()
            .record
            .peer_id,
        "lead"
    );
}

#[test]
fn a_callsign_is_found_with_or_without_the_at_sign_and_before_a_role() {
    let mut otter = known("claude:1", "live", None);
    otter.record.callsign = Some("amber-otter".into());
    let peers = vec![otter, known("claude:2", "live", Some("amber-otter"))];
    for target in ["amber-otter", "@amber-otter", " @Amber-Otter "] {
        assert_eq!(
            resolve_target_from_list(&peers, target)
                .unwrap()
                .record
                .peer_id,
            "claude:1",
            "{target}"
        );
    }
    assert!(matches!(
        resolve_target_from_list(&peers, "@nobody"),
        Err(PeerResolutionError::NotFound { .. })
    ));
}

/// A terminal is where its agent runs, whether or not the agent said so. A peer that names it as its
/// own gets no mail for it alone, unless it is the only one there.
#[test]
fn a_terminal_an_agent_is_seen_in_is_no_other_peers_alone() {
    let seen_in = |leftover: bool| {
        let mut peer = known("claude:victim", "live", None);
        peer.seen = Some(SeenSession {
            terminal_session_id: Some("term-2".into()),
            leftover,
            ..Default::default()
        });
        peer
    };
    let mut says_so = known("claude:other", "live", None);
    says_so.record.terminal_session_id = Some("term-2".into());
    let found = |peers: &[ReconciledPeer]| {
        resolve_target_from_list(peers, "term-2").map(|p| p.record.peer_id)
    };
    assert_eq!(found(&[seen_in(false)]).unwrap(), "claude:victim");
    let both = found(&[says_so.clone(), seen_in(false)]).unwrap_err();
    assert!(
        matches!(&both, PeerResolutionError::AmbiguousPeer { candidates, .. }
        if candidates.len() == 2)
    );
    assert_eq!(found(&[says_so, seen_in(true)]).unwrap(), "claude:other");
}

// Files of other builds

#[test]
fn files_from_before_these_fields_still_load() {
    let bus = Bus::new();
    bus.write(
        PEERS_FILE,
        &serde_json::json!({ "peers": [{
            "peer_id": "claude:old", "provider": "claude", "surface": "terminal",
            "worktree_path": "/w", "turn_state": "idle", "updated_at_ms": now_epoch_ms(),
        }]}),
    );
    bus.write(
        MESSAGES_FILE,
        &serde_json::json!({ "next_seq": 1, "dropped_before_seq": 0, "messages": [{
            "seq": 1, "from_agent": "claude:old", "to_agent": "claude:new", "kind": "note",
            "body": "b", "branch": null, "created_at_ms": 1,
        }]}),
    );
    bus.write(
        HANDOFFS_FILE,
        &serde_json::json!({ "handoffs": [{
            "handoff_id": "h-old", "title": "t", "summary": "s", "from_peer": "claude:lead",
            "to_peer": "claude:old", "status": "accepted", "task_id": "T-9",
            "created_at_ms": 1, "updated_at_ms": 1, "thread_key": "handoff-h-old", "seq": 1,
        }]}),
    );
    let peer = bus.stored("claude:old").unwrap();
    assert_eq!((peer.callsign, peer.job_id), (None, None));
    let page = read_messages(bus.repo(), None, 0).unwrap();
    assert_eq!(page.messages[0].job_id, None);
    let by_job = list_work_handoffs_filtered(
        bus.repo(),
        WorkHandoffFilter {
            job_id: Some("T-9".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(by_job.len(), 1, "an old record is found by its task's job");
    assert!(!by_job[0].lapsed);

    // And the version does not move, so the build that wrote them reads them back.
    register(&bus, session(SID_A)).unwrap();
    bus.post("claude:old", "claude:new", "t");
    bus.offer("h-new", "claude:old", None).unwrap();
    for file in [PEERS_FILE, MESSAGES_FILE, HANDOFFS_FILE] {
        assert_eq!(bus.read(file)["version"], 1, "{file}");
    }
}

#[test]
fn unknown_fields_of_every_file_survive_a_rewrite_and_reach_no_reader() {
    let bus = Bus::new();
    register(&bus, session(SID_A)).unwrap();
    bus.post("claude:a", "claude:b", "t");
    bus.offer("h-1", "claude:b", None).unwrap();
    register_or_update_lane(
        bus.repo(),
        "claude:b",
        "main",
        None,
        &[],
        &["src/a.rs".into()],
        &[],
    )
    .unwrap();
    let files = [
        (PEERS_FILE, "peers"),
        (MESSAGES_FILE, "messages"),
        (HANDOFFS_FILE, "handoffs"),
        (CLAIMS_FILE, "lanes"),
    ];
    for (file, list) in files {
        let mut state = bus.read(file);
        state["later"] = "file".into();
        state[list][0]["later"] = serde_json::json!({ "row": 1 });
        bus.write(file, &state);
    }
    register(&bus, session(SID_B)).unwrap();
    bus.post("claude:a", "claude:b", "t");
    bus.offer("h-2", "claude:b", None).unwrap();
    register_or_update_lane(
        bus.repo(),
        "claude:c",
        "main",
        None,
        &[],
        &["src/b.rs".into()],
        &[],
    )
    .unwrap();
    for (file, list) in files {
        let state = bus.read(file);
        assert_eq!(state["later"], "file", "{file}");
        let carried = state[list]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["later"]["row"] == 1)
            .count();
        assert_eq!(carried, 1, "{file}");
    }
    let shown = serde_json::to_string(&(
        list_reconciled_peers(bus.repo()).unwrap(),
        read_messages(bus.repo(), None, 0).unwrap(),
        list_work_handoffs(bus.repo(), None, None).unwrap(),
        list_lanes(bus.repo()).unwrap(),
    ))
    .unwrap();
    assert!(!shown.contains("later"), "{shown}");
}

#[test]
fn a_handoff_status_of_another_build_costs_only_that_handoff() {
    let bus = Bus::new();
    bus.offer("h-1", "claude:b", None).unwrap();
    bus.offer("h-2", "claude:b", None).unwrap();
    let mut state = bus.read(HANDOFFS_FILE);
    state["handoffs"][0]["status"] = "paused".into();
    bus.write(HANDOFFS_FILE, &state);

    let listed = list_work_handoffs(bus.repo(), None, None).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].handoff_id, "h-2");
    assert!(open_handoff_ids(bus.repo()).unwrap().contains("h-1"));
    let transition = transition_work_handoff(
        bus.repo(),
        MessageOrigin::Person,
        "user",
        "h-1",
        HandoffStatus::Cancelled,
        None,
        None,
    )
    .map(|_| ());
    for err in [
        get_work_handoff(bus.repo(), "h-1").map(|_| ()).unwrap_err(),
        transition.unwrap_err(),
    ] {
        assert!(err.message().starts_with("handoff_unreadable:"));
    }
    // Another handoff is still written, and the row goes back as it was.
    bus.offer("h-3", "claude:b", None).unwrap();
    assert!(bus.read(HANDOFFS_FILE)["handoffs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|h| h["handoff_id"] == "h-1" && h["status"] == "paused"));
    assert!(
        bus.offer("h-1", "claude:b", None).is_err(),
        "its id is taken"
    );

    // A row that names nothing is damage.
    let mut state = bus.read(HANDOFFS_FILE);
    state["handoffs"][0] = serde_json::json!({ "status": "paused" });
    bus.write(HANDOFFS_FILE, &state);
    assert!(list_work_handoffs(bus.repo(), None, None).is_err());
}

// Jobs and labels

#[test]
fn a_message_and_a_handoff_carry_their_job() {
    let bus = Bus::new();
    let sent = post_labelled_message(
        bus.repo(),
        MessageOrigin::Agent,
        "claude:a",
        Some("claude:b"),
        Some("work"),
        "note",
        "text",
        None,
        Some("m-1"),
        None,
        1,
        6,
        MessageLabels {
            job_id: Some("T-7".into()),
            from_role: Some("planner".into()),
            from_callsign: Some("amber-otter".into()),
            change: None,
        },
    )
    .unwrap();
    assert_eq!(sent.from_agent, "claude:a", "the sender is its id");
    assert_eq!(sent.from_role.as_deref(), Some("planner"));
    bus.post("claude:a", "claude:b", "other");
    let threads = |job: &str| {
        list_inbox_threads_filtered(
            bus.repo(),
            InboxThreadFilter {
                job_id: Some(job.into()),
                ..Default::default()
            },
        )
        .unwrap()
        .into_iter()
        .map(|t| t.thread_key)
        .collect::<Vec<_>>()
    };
    assert_eq!(threads("T-7"), ["work"]);
    bus.offer("h-1", "claude:b", None).unwrap();
    let handoff = get_work_handoff(bus.repo(), "h-1").unwrap().unwrap();
    assert_eq!(handoff.job_id.as_deref(), Some("T-7"));
    assert_eq!(threads("T-7").len(), 2, "the offer's thread is on the job");
    assert!(threads("T-8").is_empty());
}

// Lapsed offers

#[test]
fn a_lapsed_offer_is_reported_by_a_read_and_closed_by_the_next_write() {
    let bus = Bus::new();
    let now = now_epoch_ms();
    bus.offer("h-late", "claude:b", Some(now - 1)).unwrap();
    let before = fs::read(bus.lanes().join(HANDOFFS_FILE)).unwrap();
    let read = get_work_handoff(bus.repo(), "h-late").unwrap().unwrap();
    assert!(read.lapsed);
    assert_eq!(read.status, HandoffStatus::Offered);
    assert_eq!(
        before,
        fs::read(bus.lanes().join(HANDOFFS_FILE)).unwrap(),
        "a read writes nothing"
    );

    bus.offer("h-next", "claude:b", None).unwrap();
    let closed = get_work_handoff(bus.repo(), "h-late").unwrap().unwrap();
    assert_eq!(closed.status, HandoffStatus::Cancelled);
    assert_eq!(closed.closed_by.as_deref(), Some(CLOSED_BY_TTL));
    assert!(!closed.lapsed);
    let told = read_thread_messages(bus.repo(), Some("handoff-h-late"), None, 0)
        .unwrap()
        .messages;
    let notice = told.last().unwrap();
    assert_eq!(notice.kind, crate::engine::handoff::HANDOFF_UPDATE_KIND);
    assert_eq!(notice.from_agent, DELIVERY_NOTICE_SENDER);
    assert_eq!(notice.to_agent.as_deref(), Some("claude:lead"));
    assert_eq!(notice.job_id.as_deref(), Some("T-7"));
}

#[test]
fn work_done_on_an_offer_the_clock_closed_still_counts() {
    let bus = Bus::new();
    let root = bus.dir.path();
    crate::test_support::commit_at(root, "base", 1_700_000_000, "a@b.test");
    let work_ref = |id: &str| format!("{}{id}", crate::engine::handoff::REF_PREFIX);
    let has_ref = |id: &str| {
        !crate::test_support::git_stdout(root, &["for-each-ref", &work_ref(id)])
            .trim()
            .is_empty()
    };
    for id in ["h-late", "h-off"] {
        crate::test_support::git_in(root, &["update-ref", &work_ref(id), "HEAD"]);
        bus.offer(id, "claude:b", Some(now_epoch_ms() - 1)).unwrap();
    }
    transition_work_handoff(
        bus.repo(),
        MessageOrigin::Agent,
        "claude:lead",
        "h-off",
        HandoffStatus::Cancelled,
        None,
        None,
    )
    .unwrap();
    assert!(!has_ref("h-off"), "a party ended it");

    // Its addressee is at work and never said so. An unrelated write closes it.
    bus.offer("h-next", "claude:c", None).unwrap();
    let closed = get_work_handoff(bus.repo(), "h-late").unwrap().unwrap();
    assert_eq!(closed.closed_by.as_deref(), Some(CLOSED_BY_TTL));
    assert!(has_ref("h-late"), "the work it starts from stays");
    let told: Vec<Option<String>> =
        read_thread_messages(bus.repo(), Some("handoff-h-late"), None, 0)
            .unwrap()
            .messages
            .into_iter()
            .filter(|m| m.kind == crate::engine::handoff::HANDOFF_UPDATE_KIND)
            .map(|m| m.to_agent)
            .collect();
    assert_eq!(
        told,
        [
            Some("claude:b".to_string()),
            Some("claude:lead".to_string())
        ]
    );
    assert!(!terminal_handoff_threads(&bus.lanes()).contains("handoff-h-late"));

    let done = record_handoff_result(
        bus.repo(),
        "h-late",
        HandoffStatus::Completed,
        Some("done"),
        None,
        ResultCheck {
            verified: true,
            commits_ahead: None,
        },
    )
    .unwrap()
    .unwrap();
    assert_eq!(done.note, None);
    assert_eq!(done.handoff.status, HandoffStatus::Completed);
    assert_eq!(done.handoff.verified, Some(true));
    assert!(!has_ref("h-late"), "now it has ended");
    assert!(terminal_handoff_threads(&bus.lanes()).contains("handoff-h-late"));
}

/// An offer older than the sweep's two weeks was closed by one write and lost its snapshot to the
/// next, because only the snapshot's age counted.
#[test]
fn an_old_offer_keeps_its_snapshot_for_two_weeks_after_the_clock_closed_it() {
    use crate::engine::handoff::{sweep_stale_work_refs, work_ref_name, WORK_REF_MAX_AGE_SECS};
    let bus = Bus::new();
    let root = bus.dir.path();
    // The snapshot is years old.
    crate::test_support::commit_at(root, "base", 1_700_000_000, "a@b.test");
    crate::test_support::git_in(root, &["update-ref", &work_ref_name("h-old"), "HEAD"]);
    bus.offer("h-old", "claude:b", Some(now_epoch_ms() - 1))
        .unwrap();
    bus.offer("h-next", "claude:c", None).unwrap();
    let closed = get_work_handoff(bus.repo(), "h-old").unwrap().unwrap();
    assert!(closed.ended_by_clock());
    assert!(!open_handoff_ids(bus.repo()).unwrap().contains("h-old"));

    let sweep = |now_ms: u64| {
        let keep = handoff_ids_keeping_refs(bus.repo(), now_ms).unwrap();
        assert!(keep.contains("h-next"), "an open one is always kept");
        let now = i64::try_from(now_ms / 1000).unwrap();
        sweep_stale_work_refs(root, now, WORK_REF_MAX_AGE_SECS, &keep).unwrap()
    };
    let day = 24 * 60 * 60 * 1000;
    assert!(sweep(closed.updated_at_ms).is_empty());
    assert!(sweep(closed.updated_at_ms + 13 * day).is_empty());
    assert_eq!(
        sweep(closed.updated_at_ms + 15 * day),
        [work_ref_name("h-old")]
    );
}

#[test]
fn a_lapsed_offer_cannot_be_taken_up_but_can_be_declined() {
    let bus = Bus::new();
    let late = now_epoch_ms() - 1;
    let to = |id: &str, next: HandoffStatus| {
        transition_work_handoff(
            bus.repo(),
            MessageOrigin::Agent,
            "claude:b",
            id,
            next,
            None,
            None,
        )
    };
    bus.offer("h-1", "claude:b", Some(late)).unwrap();
    let err = to("h-1", HandoffStatus::Accepted).unwrap_err();
    assert!(err.message().starts_with("handoff_lapsed:"));
    let closed = get_work_handoff(bus.repo(), "h-1").unwrap().unwrap();
    assert_eq!(closed.status, HandoffStatus::Cancelled);

    bus.offer("h-2", "claude:b", Some(late)).unwrap();
    let (declined, _) = to("h-2", HandoffStatus::Declined).unwrap();
    assert_eq!(declined.status, HandoffStatus::Declined);
    assert_eq!(
        declined.closed_by.as_deref(),
        Some(CLOSED_BY_AGENT_TRANSITION)
    );

    // Work that was accepted in time goes on past the offer's limit.
    let soon = now_epoch_ms() + 60_000;
    bus.offer("h-3", "claude:b", Some(soon)).unwrap();
    to("h-3", HandoffStatus::Accepted).unwrap();
    let mut state = bus.read(HANDOFFS_FILE);
    for h in state["handoffs"].as_array_mut().unwrap() {
        if h["handoff_id"] == "h-3" {
            h["expires_at_ms"] = 1.into();
        }
    }
    bus.write(HANDOFFS_FILE, &state);
    assert!(!get_work_handoff(bus.repo(), "h-3").unwrap().unwrap().lapsed);
    to("h-3", HandoffStatus::InProgress).unwrap();
}

#[test]
fn a_full_handoff_file_gives_way_only_where_nobody_can_be_working() {
    let row = |id: usize, to: &str, updated: u64, status: &str| -> AgentWorkHandoff {
        serde_json::from_value(serde_json::json!({
            "handoff_id": format!("h-{id}"), "title": "t", "summary": "s",
            "from_peer": "claude:lead", "to_peer": to, "status": status,
            "created_at_ms": 1, "updated_at_ms": updated, "expires_at_ms": 1,
            "thread_key": format!("handoff-h-{id}"), "seq": id,
        }))
        .unwrap()
    };
    let here: PeerRecord = known("claude:here", "live", None).record;
    let now = 10 * HANDOFF_DEFAULT_TTL_MS;
    let full = |to: &str, updated: u64| HandoffsState {
        handoffs: (0..MAX_HANDOFFS)
            .map(|i| row(i, to, updated + i as u64, "in_progress"))
            .collect(),
        ..Default::default()
    };
    let peers = std::slice::from_ref(&here);
    let alive = |_: &PeerRecord| false;
    // Somebody is registered under it, however old the work is.
    assert!(make_room_for_handoff(&mut full("claude:here", 1), peers, now, &alive).is_err());
    // Nobody is, but the work changed within a lifetime.
    assert!(
        make_room_for_handoff(&mut full("claude:gone", now - 1000), peers, now, &alive).is_err()
    );
    // Nobody is, and it is old: the oldest gives way and its offerer is to be told.
    let mut state = full("claude:gone", 1);
    let gone = make_room_for_handoff(&mut state, peers, now, &alive)
        .unwrap()
        .unwrap();
    assert_eq!(gone.handoff_id, "h-0");
    assert_eq!(gone.closed_by.as_deref(), Some(CLOSED_BY_TTL));
    assert_eq!(state.handoffs.len(), MAX_HANDOFFS - 1);
    // The addressee's process is gone.
    assert!(
        make_room_for_handoff(&mut full("claude:here", 1), peers, now, &|_| true)
            .unwrap()
            .is_some()
    );
    // A record that ended goes before any open one, and nobody needs telling.
    let mut state = full("claude:gone", 1);
    state.handoffs[5] = row(5, "claude:gone", now, "completed");
    assert!(make_room_for_handoff(&mut state, peers, now, &alive)
        .unwrap()
        .is_none());
    assert!(state.handoffs.iter().all(|h| h.handoff_id != "h-5"));
}

// Hops

#[test]
fn a_flat_post_neither_resets_nor_lowers_a_threads_hop_limit() {
    let bus = Bus::new();
    let turn = |from: &str, to: &str, max: u32| {
        post_peer_message(
            bus.repo(),
            MessageOrigin::Agent,
            from,
            Some(to),
            Some("t"),
            "note",
            "text",
            None,
            None,
            1,
            max,
        )
        .unwrap()
    };
    let flat = |origin: MessageOrigin, from: &str, kind: &str| {
        post_thread_message(
            bus.repo(),
            origin,
            from,
            None,
            Some("t"),
            kind,
            "text",
            None,
        )
        .unwrap()
    };
    assert_eq!(turn("claude:a", "claude:b", 9).hop, Some(1));
    assert_eq!(turn("claude:b", "claude:a", 9).hop, Some(2));
    let post = flat(MessageOrigin::Agent, "claude:c", "note");
    assert_eq!((post.hop, post.max_hops), (Some(1), Some(9)));
    flat(
        MessageOrigin::Agent,
        "claude:c",
        crate::engine::handoff::HANDOFF_UPDATE_KIND,
    );
    let next = turn("claude:a", "claude:b", 9);
    assert_eq!((next.hop, next.max_hops), (Some(3), Some(9)));
    // A person's message starts the climb again; the ceiling stays the thread's.
    flat(MessageOrigin::Person, "user", "reply");
    let after = turn("claude:b", "claude:a", 32);
    assert_eq!((after.hop, after.max_hops), (Some(1), Some(9)));
}

/// An agent may send the kind a handoff's transitions use, and such messages climb like any other.
#[test]
fn messages_of_the_update_kind_climb_and_a_handoffs_own_updates_do_not() {
    let bus = Bus::new();
    let update = |from: &str, thread: &str, max_hops: u32| {
        let sent = post_peer_message(
            bus.repo(),
            MessageOrigin::Agent,
            from,
            None,
            Some(thread),
            crate::engine::handoff::HANDOFF_UPDATE_KIND,
            "text",
            None,
            None,
            1,
            max_hops,
        )
        .unwrap();
        (sent.hop, sent.max_hops)
    };
    let sent = ["claude:a", "claude:b", "claude:a", "claude:b"]
        .map(|from| update(from, "t", DEFAULT_MAX_HOPS).0);
    assert_eq!(sent, [Some(1), Some(2), Some(3), Some(4)]);
    // The limit the first one chose holds for the thread.
    update("claude:a", "short", 2);
    let next = update("claude:b", "short", DEFAULT_MAX_HOPS);
    assert_eq!(next, (Some(2), Some(2)));

    bus.offer("h-1", "claude:b", None).unwrap();
    let to = |origin, by: &str, next| {
        transition_work_handoff(bus.repo(), origin, by, "h-1", next, None, None).unwrap()
    };
    let agent = MessageOrigin::Agent;
    to(agent, "claude:b", HandoffStatus::Accepted);
    to(agent, "claude:b", HandoffStatus::InProgress);
    to(agent, "claude:b", HandoffStatus::Blocked);
    let first = bus.post("claude:b", "claude:lead", "handoff-h-1");
    assert_eq!(first.hop, Some(2), "three updates took nothing");
    // A person who moves the handoff on does not start the climb again.
    to(
        MessageOrigin::Person,
        "developer",
        HandoffStatus::InProgress,
    );
    let next = bus.post("claude:lead", "claude:b", "handoff-h-1");
    assert_eq!(next.hop, Some(3));
}

#[test]
fn agents_that_answer_each_other_reach_the_limit() {
    let bus = Bus::new();
    let mut hops = Vec::new();
    for turn in 0..DEFAULT_MAX_HOPS + 2 {
        let from = if turn % 2 == 0 {
            "claude:a"
        } else {
            "claude:b"
        };
        let answer = answer_ask(bus.repo(), MessageOrigin::Agent, from, "t", "text").unwrap();
        assert_eq!(answer.max_hops, Some(DEFAULT_MAX_HOPS));
        hops.push(answer.hop.unwrap());
    }
    assert!(hops.windows(2).all(|w| w[0] <= w[1]), "{hops:?}");
    assert!(*hops.last().unwrap() >= DEFAULT_MAX_HOPS, "{hops:?}");
}

// Sequence recovery

#[test]
fn next_seq_is_recovered_from_a_damaged_file_this_build_wrote() {
    let state = MessagesState {
        version: AGENT_BUS_SCHEMA_VERSION,
        next_seq: 9_000_000_000_123,
        dropped_before_seq: 5,
        messages: Vec::new(),
    };
    for bytes in [
        serde_json::to_vec(&state).unwrap(),
        serde_json::to_vec_pretty(&state).unwrap(),
    ] {
        // Cut in the rows, as a write that stopped short leaves it.
        let cut = &bytes[..bytes.len() - 2];
        assert_eq!(prefix_next_seq(cut), Some(9_000_000_000_123));
    }
    for (head, want) in [
        (r#"{"next_seq": 7, "messages": ["#, Some(7)),
        (
            r#"{"note": "a \" b, \"next_seq\": 3", "next_seq": 7,"#,
            Some(7),
        ),
        // A body may say anything: nothing past the first list is read.
        (r#"{"version": 1, "messages": [{"next_seq": 7, "#, None),
        (r#"{"version": 1, "x": {"next_seq": 7}, "#, None),
        // Cut inside the number.
        (r#"{"version": 1, "next_seq": 7"#, None),
        (r#"{"version": 1, "next_seq": null, "#, None),
        ("", None),
    ] {
        assert_eq!(prefix_next_seq(head.as_bytes()), want, "{head}");
    }
}

#[test]
fn a_repair_never_reuses_a_seq_when_the_clock_is_behind_the_file() {
    // The file, and the copy an earlier repair set aside, both hold a seq past the clock.
    let ahead = now_epoch_ms() + 1_000_000_000;
    let damaged = {
        let bytes = serde_json::to_vec_pretty(&MessagesState {
            version: AGENT_BUS_SCHEMA_VERSION,
            next_seq: ahead,
            dropped_before_seq: 0,
            messages: Vec::new(),
        })
        .unwrap();
        bytes[..bytes.len() - 3].to_vec()
    };
    let bus = Bus::new();
    fs::write(bus.lanes().join(MESSAGES_FILE), &damaged).unwrap();
    assert!(bus.post("claude:a", "claude:b", "t").seq > ahead);

    let aside: Vec<PathBuf> = fs::read_dir(bus.lanes())
        .unwrap()
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            name.starts_with(MESSAGES_FILE) && name != MESSAGES_FILE
        })
        .collect();
    assert!(!aside.is_empty(), "the damaged file is set aside");
    // A repair cut short left no main file at all.
    fs::remove_file(bus.lanes().join(MESSAGES_FILE)).unwrap();
    assert!(bus.post("claude:a", "claude:b", "t").seq > ahead);
}

// The registry's cap

#[test]
fn a_full_registry_drops_a_dead_peer_before_a_live_one() {
    let peers: Vec<PeerRecord> = (0..MAX_PEER_RECORDS)
        .map(|i| {
            let mut p = known(&format!("claude:{i:04}"), "live", None).record;
            p.updated_at_ms = 100 + i as u64;
            p
        })
        .collect();
    let mut with_dead = peers.clone();
    make_room_for_peer(&mut with_dead, &|p| p.peer_id == "claude:0003");
    assert_eq!(with_dead.len(), MAX_PEER_RECORDS - 1);
    assert!(with_dead.iter().any(|p| p.peer_id == "claude:0000"));
    assert!(with_dead.iter().all(|p| p.peer_id != "claude:0003"));

    let probes = std::cell::Cell::new(0);
    let mut all_live = peers;
    make_room_for_peer(&mut all_live, &|_| {
        probes.set(probes.get() + 1);
        false
    });
    assert!(all_live.iter().all(|p| p.peer_id != "claude:0000"));
    assert_eq!(all_live.len(), MAX_PEER_RECORDS - 1);
    assert_eq!(probes.get(), MAX_PRUNE_PROBES);
}

fn ask_on(bus: &Bus, from: &str, thread: &str) -> AgentBusMessage {
    post_peer_message(
        bus.repo(),
        MessageOrigin::Agent,
        from,
        None,
        Some(thread),
        "ask",
        "which one?",
        None,
        None,
        1,
        DEFAULT_MAX_HOPS,
    )
    .unwrap()
}

fn answer_on(bus: &Bus, from: &str, thread: &str) -> AskAnswer {
    answer_open_ask(
        bus.repo(),
        MessageOrigin::Agent,
        from,
        thread,
        "this one",
        MessageLabels::default(),
    )
    .unwrap()
}

#[test]
fn an_answer_goes_to_every_agent_whose_ask_is_open_as_one_turn() {
    let bus = Bus::new();
    ask_on(&bus, "claude:one", "t");
    ask_on(&bus, "claude:two", "t");
    ask_on(&bus, "claude:one", "t");
    let answer = answer_on(&bus, "claude:three", "t");
    assert!(answer.open_ask);
    let mut to: Vec<&str> = answer
        .messages
        .iter()
        .filter_map(|m| m.to_agent.as_deref())
        .collect();
    to.sort_unstable();
    assert_eq!(to, ["claude:one", "claude:two"]);
    let hops: Vec<_> = answer.messages.iter().map(|m| m.hop).collect();
    assert_eq!(hops[0], hops[1], "the copies are one turn of the thread");
    // Each answered ask is closed, and a later answer still goes to whoever asked last.
    let late = answer_on(&bus, "claude:three", "t");
    assert!(!late.open_ask);
    assert_eq!(late.messages[0].to_agent.as_deref(), Some("claude:one"));
}

#[test]
fn an_answer_on_a_thread_nobody_asked_on_says_there_was_no_ask() {
    let bus = Bus::new();
    let answer = answer_on(&bus, "claude:three", "t-typo");
    assert!(!answer.open_ask);
    assert_eq!(answer.messages.len(), 1);
    assert_eq!(answer.messages[0].to_agent, None);
}

#[test]
fn a_person_may_withdraw_any_ask_and_an_answered_one_cannot_be_withdrawn() {
    let bus = Bus::new();
    let withdraw = |origin: MessageOrigin, from: &str| {
        withdraw_open_ask(
            bus.repo(),
            origin,
            from,
            "t",
            "done",
            MessageLabels::default(),
        )
    };
    ask_on(&bus, "claude:one", "t");
    let refused = withdraw(MessageOrigin::Agent, "claude:two").unwrap_err();
    assert!(refused.message().contains("ask_not_yours:"));
    let done = withdraw(MessageOrigin::Person, "user").unwrap();
    assert_eq!(done.withdrawn.len(), 1);
    ask_on(&bus, "claude:one", "t");
    answer_on(&bus, "claude:two", "t");
    let before = read_messages(bus.repo(), None, 0).unwrap().messages.len();
    let gone = withdraw(MessageOrigin::Agent, "claude:one").unwrap_err();
    assert!(gone.message().contains("ask_not_found:"));
    let after = read_messages(bus.repo(), None, 0).unwrap().messages.len();
    assert_eq!(before, after, "a refusal stores nothing");
}

/// Holding the word on a row as a role does not make an agent its sender: that may be a name nobody
/// has registered. Such an agent gets no answer meant for the asker, and takes nothing back.
#[test]
fn whoever_holds_an_askers_name_as_a_role_is_not_the_asker() {
    let bus = Bus::new();
    let asked = ask_on(&bus, "old-asker", "t");
    register(
        &bus,
        PeerUpsert {
            role: Some("old-asker".into()),
            ..named("claude:holder")
        },
    )
    .unwrap();
    let refused = withdraw_open_ask(
        bus.repo(),
        MessageOrigin::Agent,
        "claude:holder",
        "t",
        "not needed",
        MessageLabels::default(),
    )
    .unwrap_err();
    assert!(refused.message().contains("ask_not_yours:"));
    let answer = answer_on(&bus, "claude:holder", "t");
    assert_eq!(answer.messages[0].to_agent.as_deref(), Some("old-asker"));

    // Nor are the two asks one asker's.
    ask_on(&bus, "old-asker", "t2");
    ask_on(&bus, "claude:holder", "t2");
    let mut to: Vec<Option<String>> = answer_on(&bus, "claude:third", "t2")
        .messages
        .into_iter()
        .map(|m| m.to_agent)
        .collect();
    to.sort();
    assert_eq!(to, [Some("claude:holder".into()), Some("old-asker".into())]);

    // The same holds for the offer of a handoff, which only its offerer cancels.
    use crate::engine::handoff::{authorize_result, ResultStatus};
    let peers = list_stored_peers(bus.repo()).unwrap();
    let cancel = |by: &str| authorize_result(&asked, &peers, by, ResultStatus::Cancelled);
    assert!(cancel("claude:holder").is_err());
    assert!(cancel("old-asker").is_ok());
}

/// Rows of an older build name their sender by the role it gave, and nothing on them says whose it
/// was. Its holder is told so and who can still take them back; under a name of its own it can.
#[test]
fn what_an_agent_wrote_under_its_role_is_taken_back_by_a_person() {
    let bus = Bus::new();
    let lead = PeerUpsert {
        role: Some("lead".into()),
        ..named("claude:one")
    };
    register(&bus, lead).unwrap();
    let withdraw = |origin, by: &str| {
        withdraw_open_ask(
            bus.repo(),
            origin,
            by,
            "t",
            "not needed",
            MessageLabels::default(),
        )
    };
    let says_why = |refused: &str| {
        refused.contains("does not show that you sent this")
            && refused.contains("ask the person to take it back")
    };
    let asked = ask_on(&bus, "lead", "t");
    let refused = withdraw(MessageOrigin::Agent, "claude:one").unwrap_err();
    assert!(refused.message().starts_with("ask_not_yours:"));
    assert!(says_why(refused.message()));
    // Whoever does not hold the role is not told that it might be its own.
    let other = withdraw(MessageOrigin::Agent, "claude:two").unwrap_err();
    assert!(other.message().starts_with("ask_not_yours:"));
    assert!(!says_why(other.message()));
    withdraw(MessageOrigin::Person, "user").expect("a person may");
    // A caller that cannot be tied to a peer asks and withdraws under the word it gave.
    ask_on(&bus, "lead", "t");
    withdraw(MessageOrigin::Agent, "lead").expect("the same name");
    ask_on(&bus, "claude:one", "t");
    withdraw(MessageOrigin::Agent, "claude:one").expect("its own name");

    // The same for an offer: its result, and its record.
    use crate::engine::handoff::{authorize_result, ResultStatus};
    let peers = list_stored_peers(bus.repo()).unwrap();
    let result = |status| authorize_result(&asked, &peers, "claude:one", status).unwrap_err();
    assert!(says_why(&result(ResultStatus::Cancelled)));
    assert!(!says_why(&result(ResultStatus::Done)));
    create_work_handoff(
        bus.repo(),
        MessageOrigin::Agent,
        WorkHandoffOffer {
            handoff_id: Some("h-1".into()),
            title: "title".into(),
            summary: "summary".into(),
            from_peer: "lead".into(),
            to_peer: "claude:b".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let cancel = |origin, by: &str| {
        transition_work_handoff(
            bus.repo(),
            origin,
            by,
            "h-1",
            HandoffStatus::Cancelled,
            None,
            None,
        )
    };
    let refused = cancel(MessageOrigin::Agent, "claude:one").unwrap_err();
    assert!(says_why(refused.message()));
    cancel(MessageOrigin::Person, "developer").expect("a person may");
}

/// An ask may be answered to the role its asker holds: that closes it.
#[test]
fn a_reply_to_the_role_of_the_asker_answers_its_ask() {
    let bus = Bus::new();
    register(
        &bus,
        PeerUpsert {
            role: Some("lead".into()),
            ..named("claude:one")
        },
    )
    .unwrap();
    ask_on(&bus, "claude:one", "t");
    post_peer_message(
        bus.repo(),
        MessageOrigin::Agent,
        "claude:two",
        Some("lead"),
        Some("t"),
        "reply",
        "this one",
        None,
        None,
        1,
        DEFAULT_MAX_HOPS,
    )
    .unwrap();
    // What the reply answered was settled when it was stored: the role is given up afterwards.
    register(
        &bus,
        PeerUpsert {
            role: Some("reviewer".into()),
            ..named("claude:one")
        },
    )
    .unwrap();
    assert_eq!(thread_status(&bus, "t"), "answered");
    assert!(!answer_on(&bus, "claude:three", "t").open_ask);
}

fn thread_status(bus: &Bus, thread: &str) -> String {
    list_inbox_threads(bus.repo(), None, None)
        .unwrap()
        .into_iter()
        .find(|t| t.thread_key == thread)
        .unwrap()
        .status
}

/// The askers whose ask is still open on `thread`.
fn open_askers(bus: &Bus, thread: &str) -> Vec<String> {
    let rows = read_messages(bus.repo(), None, 0).unwrap().messages;
    let on_thread = rows.iter().filter(|m| thread_of(m) == thread);
    let open = asks::open_asks(on_thread);
    open.iter().map(|ask| ask.from_agent.clone()).collect()
}

fn withdraw_on(bus: &Bus, origin: MessageOrigin, from: &str, thread: &str) -> AskWithdrawal {
    withdraw_open_ask(
        bus.repo(),
        origin,
        from,
        thread,
        "not needed",
        MessageLabels::default(),
    )
    .unwrap()
}

/// A person may take back every ask of a thread, also when one of them is that person's own.
#[test]
fn a_person_who_withdraws_a_thread_ends_every_ask_on_it() {
    let bus = Bus::new();
    post_thread_message(
        bus.repo(),
        MessageOrigin::Person,
        "user",
        None,
        Some("t"),
        "ask",
        "which one?",
        None,
    )
    .unwrap();
    ask_on(&bus, "claude:one", "t");
    let done = withdraw_on(&bus, MessageOrigin::Person, "user", "t");
    assert_eq!(done.withdrawn.len(), 2);
    assert!(open_askers(&bus, "t").is_empty());
    assert_eq!(thread_status(&bus, "t"), "withdrawn");
    assert!(!answer_on(&bus, "claude:three", "t").open_ask);
}

/// One asker's withdrawal leaves the other's ask waiting, and the thread, its list and the
/// eviction all say so.
#[test]
fn a_thread_stays_open_while_another_askers_ask_waits() {
    let bus = Bus::new();
    let gone = ask_on(&bus, "claude:one", "t");
    let waits = ask_on(&bus, "claude:two", "t");
    withdraw_on(&bus, MessageOrigin::Agent, "claude:one", "t");
    assert_eq!(open_askers(&bus, "t"), ["claude:two"]);
    assert_eq!(thread_status(&bus, "t"), "open");
    let open = list_inbox_threads(bus.repo(), None, Some("open")).unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].open_asks, [waits.seq]);
    let rows = read_messages(bus.repo(), None, 0).unwrap().messages;
    let pinned = pinned_message_seqs(&rows, u64::MAX, &HashSet::new());
    assert!(pinned.contains(&waits.seq) && !pinned.contains(&gone.seq));

    // An earlier build stored the same rows without saying which ask it ended, and meant all.
    let written = bus.read(MESSAGES_FILE);
    let mut earlier = written.clone();
    for row in earlier["messages"].as_array_mut().unwrap() {
        row.as_object_mut().unwrap().remove("closes");
    }
    assert_ne!(earlier, written);
    bus.write(MESSAGES_FILE, &earlier);
    assert_eq!(thread_status(&bus, "t"), "withdrawn");
    assert!(open_askers(&bus, "t").is_empty());
    bus.write(MESSAGES_FILE, &written);

    let answer = answer_on(&bus, "claude:three", "t");
    assert_eq!(answer.messages.len(), 1);
    assert_eq!(answer.messages[0].to_agent.as_deref(), Some("claude:two"));
    assert_eq!(thread_status(&bus, "t"), "answered");
}

/// A delegator calls its own ask off with a result it sends to the worker.
#[test]
fn a_result_ends_the_ask_of_whoever_sends_it() {
    let bus = Bus::new();
    ask_on(&bus, "claude:lead", "t");
    let result = |to: &str| {
        post_peer_message(
            bus.repo(),
            MessageOrigin::Agent,
            "claude:lead",
            Some(to),
            Some("t"),
            crate::engine::handoff::RESULT_KIND,
            "text",
            None,
            None,
            1,
            DEFAULT_MAX_HOPS,
        )
        .unwrap()
    };
    result("claude:worker");
    assert!(open_askers(&bus, "t").is_empty());
}

/// The rows stored before one failed are on the bus. They are returned, so the caller delivers
/// them, and whoever got none keeps an open ask.
#[test]
fn an_answer_that_did_not_reach_every_asker_is_still_delivered_to_the_others() {
    let bus = Bus::new();
    ask_on(&bus, "claude:one", "t");
    ask_on(&bus, "claude:two", "t");
    let mut state = bus.read(MESSAGES_FILE);
    state["next_seq"] = (MAX_JSON_SAFE_SEQ - 1).into();
    bus.write(MESSAGES_FILE, &state);

    let answer = answer_on(&bus, "claude:three", "t");
    assert!(answer.incomplete.is_some());
    assert_eq!(answer.messages.len(), 1);
    assert_eq!(answer.messages[0].to_agent.as_deref(), Some("claude:one"));
    assert_eq!(open_askers(&bus, "t"), ["claude:two"]);

    let delivery = crate::mcp::a2a::deliver_answer(bus.repo(), &answer);
    assert_eq!(delivery["deliveries"].as_array().unwrap().len(), 1);
    let note = delivery["note"].as_str().unwrap();
    assert!(note.starts_with("Not every agent that asked was answered"));
}

/// One copy of an ask that `claude:lead` sends to several agents on thread `t`.
fn ask_copy(bus: &Bus, send: &str, to: &str) -> Result<AgentBusMessage, CommandError> {
    ask_copy_of(bus, "claude:lead", "t", send, to)
}

fn ask_copy_of(
    bus: &Bus,
    from: &str,
    thread: &str,
    send: &str,
    to: &str,
) -> Result<AgentBusMessage, CommandError> {
    post_message_with_brief(
        bus.repo(),
        MessageOrigin::Agent,
        from,
        Some(to),
        Some(thread),
        "ask",
        "which one?",
        None,
        Some(&format!("{from}-{thread}-{send}-{to}").replace([':', '.'], "-")),
        None,
        1,
        DEFAULT_MAX_HOPS,
        MessageLabels::default(),
        None,
        Some(send),
    )
}

fn ask_three(bus: &Bus, send: &str) {
    for to in ["claude:a", "claude:b", "claude:c"] {
        ask_copy(bus, send, to).unwrap();
    }
}

/// Each copy used to replace the one before it, so that only the last was open, and a withdrawal
/// ended and named just that one.
#[test]
fn a_withdrawal_ends_every_copy_of_an_ask_and_goes_to_each_recipient() {
    let bus = Bus::new();
    ask_three(&bus, "one");
    assert_eq!(open_askers(&bus, "t").len(), 3);
    // The same send again stores nothing new, and one that reaches another agent joins it.
    ask_three(&bus, "one");
    ask_copy(&bus, "one", "claude:d").unwrap();
    assert_eq!(open_askers(&bus, "t").len(), 4);
    // The next send replaces the whole of the last one.
    ask_three(&bus, "two");
    assert_eq!(open_askers(&bus, "t").len(), 3);

    let done = withdraw_on(&bus, MessageOrigin::Agent, "claude:lead", "t");
    assert!(done.incomplete.is_none());
    assert_eq!(done.withdrawn.len(), 3);
    let to: Vec<_> = done.messages.iter().map(|m| m.to_agent.clone()).collect();
    assert_eq!(
        to,
        ["claude:a", "claude:b", "claude:c"].map(|to| Some(to.to_string()))
    );
    assert!(open_askers(&bus, "t").is_empty());
    assert_eq!(thread_status(&bus, "t"), "withdrawn");
}

/// As for an ask that went to one agent: the first answer is the answer.
#[test]
fn an_answer_from_one_recipient_ends_every_copy_of_an_ask() {
    let bus = Bus::new();
    ask_three(&bus, "one");
    let answer = answer_on(&bus, "claude:b", "t");
    assert!(answer.open_ask);
    assert_eq!(answer.messages.len(), 1);
    assert_eq!(answer.messages[0].to_agent.as_deref(), Some("claude:lead"));
    assert_eq!(answer.messages[0].closes.as_ref().map(Vec::len), Some(3));
    assert!(open_askers(&bus, "t").is_empty());
    assert_eq!(thread_status(&bus, "t"), "answered");
}

/// The copies are stored one by one, so an answer, a withdrawal or the next ask can come before
/// the last of them.
#[test]
fn a_copy_that_comes_after_its_ask_has_ended_is_refused() {
    let bus = Bus::new();
    let refused = |send: &str| {
        let refused = ask_copy(&bus, send, "claude:late").unwrap_err();
        assert!(refused.message().starts_with("ask_ended:"));
    };
    ask_three(&bus, "one.1");
    answer_on(&bus, "claude:a", "t");
    refused("one.1");
    refused("one.2");
    assert!(open_askers(&bus, "t").is_empty());
    assert_eq!(thread_status(&bus, "t"), "answered");

    ask_three(&bus, "two.1");
    withdraw_on(&bus, MessageOrigin::Agent, "claude:lead", "t");
    refused("two.1");
    assert!(open_askers(&bus, "t").is_empty());
    assert_eq!(thread_status(&bus, "t"), "withdrawn");

    ask_three(&bus, "three.1");
    ask_three(&bus, "four.1");
    refused("three.1");
    assert_eq!(open_askers(&bus, "t").len(), 3, "the newer ask stays");
    ask_copy(&bus, "four.1", "claude:late").expect("its ask is open");
}

/// The copies of one call are one turn. A repeat of the call, another sender and another thread
/// each take the hop they are due, whatever the id says.
#[test]
fn only_the_copies_of_one_call_share_a_hop() {
    let bus = Bus::new();
    let hop = |from: &str, thread: &str, send: &str, to: &str| {
        let row = ask_copy_of(&bus, from, thread, send, to).unwrap();
        (row.hop, row.max_hops)
    };
    let limit = Some(DEFAULT_MAX_HOPS);
    bus.post("claude:a", "claude:lead", "t");
    for n in 0..MAX_FANOUT_TARGETS - 1 {
        let to = format!("claude:{n}");
        assert_eq!(hop("claude:lead", "t", "one.1", &to), (Some(2), limit));
    }
    // A turn taken meanwhile does not move the copies that are still to be stored.
    bus.post("claude:a", "claude:lead", "t");
    bus.post("claude:a", "claude:lead", "u");
    assert_eq!(hop("claude:lead", "u", "one.1", "claude:b").0, Some(2));
    assert_eq!(hop("claude:two", "t", "one.1", "claude:b").0, Some(4));
    let last = hop("claude:lead", "t", "one.1", "claude:last");
    assert_eq!(last, (Some(2), limit));

    let bus = Bus::new();
    let hop = |send: &str, to: &str| ask_copy(&bus, send, to).unwrap().hop;
    assert_eq!(hop("one.1", "claude:a"), Some(1));
    assert_eq!(hop("one.2", "claude:b"), Some(2));
    assert_eq!(hop("one.2", "claude:c"), Some(2));
    assert_eq!(open_askers(&bus, "t").len(), 3, "a repeat joins the ask");
}

/// A row of an earlier build says nothing about its send: the newest ask of its asker is open.
#[test]
fn copies_an_earlier_build_stored_are_read_as_it_read_them() {
    let bus = Bus::new();
    ask_three(&bus, "one");
    let mut earlier = bus.read(MESSAGES_FILE);
    for row in earlier["messages"].as_array_mut().unwrap() {
        assert!(row.as_object_mut().unwrap().remove("send_id").is_some());
    }
    bus.write(MESSAGES_FILE, &earlier);
    let done = withdraw_on(&bus, MessageOrigin::Agent, "claude:lead", "t");
    assert_eq!(done.withdrawn.len(), 1);
    assert_eq!(done.messages[0].to_agent.as_deref(), Some("claude:c"));
    assert!(open_askers(&bus, "t").is_empty());
}

#[test]
fn one_ask_has_no_more_copies_than_a_send_may_reach() {
    let bus = Bus::new();
    for n in 0..MAX_FANOUT_TARGETS {
        ask_copy(&bus, "one", &format!("claude:{n}")).unwrap();
    }
    let refused = ask_copy(&bus, "one", "claude:more").unwrap_err();
    assert!(refused.message().starts_with("too_many_targets:"));
    ask_copy(&bus, "one", "claude:0").expect("a copy it already has");
    ask_copy(&bus, "two", "claude:more").expect("another send");
}

/// The copies whose withdrawal could not be stored stay open, so withdrawing again reaches them.
#[test]
fn a_withdrawal_that_did_not_reach_every_copy_leaves_the_rest_open() {
    let bus = Bus::new();
    ask_three(&bus, "one");
    let mut state = bus.read(MESSAGES_FILE);
    state["next_seq"] = (MAX_JSON_SAFE_SEQ - 1).into();
    bus.write(MESSAGES_FILE, &state);

    let done = withdraw_on(&bus, MessageOrigin::Agent, "claude:lead", "t");
    assert!(done.incomplete.is_some());
    assert_eq!((done.messages.len(), done.withdrawn.len()), (1, 1));
    assert_eq!(open_askers(&bus, "t").len(), 2);
    let told = crate::mcp::a2a::retract_withdrawn_asks(bus.repo(), &done);
    let note = told["note"].as_str().unwrap();
    assert!(note.starts_with("Not every copy of the ask was taken back"));
}

fn reply_on(bus: &Bus, thread: &str, to: Option<&str>, ends: ReplyEnds) -> AskAnswer {
    let reply = PersonsReply { to, ends };
    let (repo, branch) = (bus.repo(), Some("main"));
    post_persons_reply(
        repo,
        "developer",
        thread,
        "reply",
        "this one",
        branch,
        reply,
    )
    .unwrap()
}

fn person_asks(bus: &Bus, to: Option<&str>, thread: &str) -> AgentBusMessage {
    let (from, body) = ("developer", "which one?");
    let person = MessageOrigin::Person;
    post_thread_message(
        bus.repo(),
        person,
        from,
        to,
        Some(thread),
        "ask",
        body,
        None,
    )
    .unwrap()
}

fn agent_asks(bus: &Bus, from: &str, to: Option<&str>, thread: &str) -> AgentBusMessage {
    post_peer_message(
        bus.repo(),
        MessageOrigin::Agent,
        from,
        to,
        Some(thread),
        "ask",
        "which one?",
        None,
        None,
        1,
        DEFAULT_MAX_HOPS,
    )
    .unwrap()
}

fn told(answer: &AskAnswer) -> Vec<Option<&str>> {
    let to = answer.messages.iter().map(|m| m.to_agent.as_deref());
    to.collect()
}

/// The table on `persons_rows`, one ask at a time: what each kind of reply ends, and who gets it
/// when it names nobody, the person, or an agent that has nothing to do with the ask.
#[test]
fn what_a_persons_reply_ends_and_whom_it_reaches() {
    let bus = Bus::new();
    register(
        &bus,
        PeerUpsert {
            role: Some("reviewer".into()),
            ..named("claude:asker")
        },
    )
    .unwrap();
    let person = Some("developer");
    let peer = Some("claude:peer");
    let asker = Some("claude:asker");
    // From, to, whether an earlier build stored it, the kinds of reply that end it, and the agent
    // that is told when it ends or when nobody else is named.
    let (waiting, others, all) = (
        ReplyEnds::WaitingForAPerson,
        ReplyEnds::AskedByOthers,
        ReplyEnds::All,
    );
    let every = vec![waiting, others, all];
    let table = [
        ("claude:asker", person, false, every.clone(), asker),
        ("claude:asker", None, false, every.clone(), asker),
        ("claude:asker", None, true, every.clone(), asker),
        ("claude:asker", Some("all"), false, every.clone(), asker),
        (
            "claude:asker",
            Some("role:lead"),
            false,
            every.clone(),
            asker,
        ),
        ("claude:asker", peer, false, vec![others, all], asker),
        ("reviewer", person, false, every, Some("reviewer")),
        ("reviewer", peer, false, vec![others, all], Some("reviewer")),
        ("developer", peer, false, vec![all], peer),
        ("developer", None, false, vec![all], None),
        ("developer", Some("all"), false, vec![all], None),
    ];
    let mut threads = 0;
    for (from, to, earlier_build, ended_by, agent) in &table {
        for ends in [waiting, others, all] {
            for named in [None, person, Some("claude:named")] {
                threads += 1;
                let thread = format!("t-{threads}");
                let asked = if *from == "developer" {
                    person_asks(&bus, *to, &thread)
                } else {
                    agent_asks(&bus, from, *to, &thread)
                };
                if *earlier_build {
                    let mut state = bus.read(MESSAGES_FILE);
                    let rows = state["messages"].as_array_mut().unwrap();
                    let row = rows.last_mut().unwrap().as_object_mut().unwrap();
                    for field in ["closes", "msg_id", "hop", "max_hops"] {
                        row.remove(field);
                    }
                    bus.write(MESSAGES_FILE, &state);
                }

                let answer = reply_on(&bus, &thread, named, ends);
                let case = format!("{from} to {to:?}, {ends:?}, named {named:?}");
                let is_ended = ended_by.contains(&ends);
                let closed: Vec<u64> = answer
                    .messages
                    .iter()
                    .flat_map(|m| m.closes.clone().expect("a reply says what it ended"))
                    .collect();
                let expected = if is_ended { vec![asked.seq] } else { vec![] };
                assert_eq!(closed, expected, "{case}");
                assert_eq!(open_askers(&bus, &thread).is_empty(), is_ended, "{case}");

                let named = named.filter(|name| *name != "developer");
                let mut to: Vec<Option<&str>> = Vec::new();
                to.extend(agent.filter(|_| is_ended || named.is_none()).map(Some));
                to.extend(named.map(Some));
                if to.is_empty() {
                    to.push(None);
                }
                assert_eq!(told(&answer), to, "{case}");
            }
        }
    }
}

/// The app names the first sender of the thread, and another agent waits there. Both get the reply,
/// as one turn. A question that one agent put to another is not the person's to answer by the way.
#[test]
fn a_persons_reply_reaches_the_agent_it_names_and_leaves_agents_questions_to_them() {
    let bus = Bus::new();
    let waiting = ReplyEnds::WaitingForAPerson;
    bus.post("claude:one", "claude:two", "t");
    ask_on(&bus, "claude:two", "t");
    let answer = reply_on(&bus, "t", Some("claude:one"), waiting);
    assert_eq!(told(&answer), [Some("claude:two"), Some("claude:one")]);
    assert!(answer.messages.iter().all(|m| m.hop == Some(0)));
    assert_eq!(thread_status(&bus, "t"), "answered");

    // The agent that waits is not told twice, and the person is nobody to tell.
    for named in ["claude:two", "developer"] {
        ask_on(&bus, "claude:two", "t");
        let answer = reply_on(&bus, "t", Some(named), waiting);
        assert_eq!(told(&answer), [Some("claude:two")], "{named}");
    }

    // The reply reaches the lead, whose question to the worker stays open, also while the worker
    // waits for the person.
    agent_asks(&bus, "claude:lead", Some("claude:worker"), "work");
    for named in ["claude:lead", "developer"] {
        let answer = reply_on(&bus, "work", Some(named), waiting);
        assert_eq!(told(&answer), [Some("claude:lead")], "{named}");
        assert_eq!(open_askers(&bus, "work"), ["claude:lead"], "{named}");
    }
    ask_on(&bus, "claude:worker", "work");
    let answer = reply_on(&bus, "work", Some("claude:lead"), waiting);
    assert_eq!(told(&answer), [Some("claude:worker"), Some("claude:lead")]);
    assert_eq!(open_askers(&bus, "work"), ["claude:lead"]);

    // Settled by the person, the thread is over for everyone.
    let answer = reply_on(&bus, "work", Some("developer"), ReplyEnds::All);
    assert_eq!(told(&answer), [Some("claude:lead")]);
    assert!(open_askers(&bus, "work").is_empty());
    assert!(!reply_on(&bus, "work", Some("developer"), ReplyEnds::All).open_ask);
}

/// A person who settles a thread ends the question they asked there too, and the agent it was put
/// to is told, also when the reply names another.
#[test]
fn a_person_who_settles_a_thread_ends_their_own_ask_too() {
    let bus = Bus::new();
    for asked_back in [false, true] {
        person_asks(&bus, Some("claude:one"), "t");
        if asked_back {
            ask_on(&bus, "claude:one", "t");
        }
        let answer = reply_on(&bus, "t", Some("developer"), ReplyEnds::All);
        assert!(answer.open_ask);
        assert_eq!(told(&answer), [Some("claude:one")]);
        assert_eq!(thread_status(&bus, "t"), "answered", "{asked_back}");
    }

    bus.post("claude:one", "developer", "t2");
    person_asks(&bus, Some("claude:two"), "t2");
    let answer = reply_on(&bus, "t2", Some("claude:one"), ReplyEnds::All);
    assert_eq!(told(&answer), [Some("claude:two"), Some("claude:one")]);
    assert_eq!(thread_status(&bus, "t2"), "answered");
}

/// The app addresses a thread by its first sender, who may be the person. The reply goes to whoever
/// waits there; with nobody waiting it reaches the agent that was asked, and the question to it
/// stays open.
#[test]
fn a_persons_reply_leaves_their_own_ask_open() {
    let bus = Bus::new();
    let own = person_asks(&bus, Some("claude:one"), "t");
    for ends in [ReplyEnds::WaitingForAPerson, ReplyEnds::AskedByOthers] {
        let answer = reply_on(&bus, "t", None, ends);
        assert_eq!(told(&answer), [Some("claude:one")]);
        assert_eq!(answer.messages[0].closes, Some(vec![]));
        assert_eq!(open_askers(&bus, "t"), ["developer"]);
    }

    let asked = ask_on(&bus, "claude:one", "t");
    let answer = reply_on(&bus, "t", None, ReplyEnds::WaitingForAPerson);
    assert!(answer.open_ask);
    assert_eq!(told(&answer), [Some("claude:one")]);
    assert_eq!(answer.messages[0].closes, Some(vec![asked.seq]));
    assert_eq!(answer.messages[0].branch.as_deref(), Some("main"));
    assert_eq!(answer.messages[0].hop, Some(0));
    let settled = reply_on(&bus, "t", None, ReplyEnds::All);
    assert_eq!(settled.messages[0].closes, Some(vec![own.seq]));
    assert_eq!(thread_status(&bus, "t"), "answered");
}

/// The app names the asker as the row does, by a role, or by the id of the agent that has it.
#[test]
fn an_asker_stored_under_its_role_gets_a_persons_reply_once() {
    let bus = Bus::new();
    register(
        &bus,
        PeerUpsert {
            role: Some("reviewer".into()),
            ..named("claude:x")
        },
    )
    .unwrap();
    for given in ["reviewer", "claude:x"] {
        ask_on(&bus, "reviewer", "t");
        let answer = reply_on(&bus, "t", Some(given), ReplyEnds::WaitingForAPerson);
        assert_eq!(told(&answer), [Some("reviewer")], "{given}");
        assert_eq!(thread_status(&bus, "t"), "answered", "{given}");
    }
}

/// An answer form sent after another agent answered goes to whoever asked, not to that agent.
#[test]
fn a_late_answer_of_a_person_goes_to_the_last_asker() {
    let bus = Bus::new();
    ask_on(&bus, "claude:one", "t");
    answer_on(&bus, "claude:two", "t");
    let answer = reply_on(&bus, "t", None, ReplyEnds::AskedByOthers);
    assert!(!answer.open_ask);
    assert_eq!(told(&answer), [Some("claude:one")]);

    // Also while the person's own ask to another agent is open.
    person_asks(&bus, Some("claude:three"), "t2");
    ask_on(&bus, "claude:one", "t2");
    post_peer_message(
        bus.repo(),
        MessageOrigin::Agent,
        "claude:two",
        Some("claude:one"),
        Some("t2"),
        "reply",
        "this one",
        None,
        None,
        1,
        DEFAULT_MAX_HOPS,
    )
    .unwrap();
    assert_eq!(open_askers(&bus, "t2"), ["developer"]);
    let answer = reply_on(&bus, "t2", None, ReplyEnds::AskedByOthers);
    assert_eq!(told(&answer), [Some("claude:one")]);
    assert_eq!(open_askers(&bus, "t2"), ["developer"]);
}

/// The copies of an ask to several are one ask for a person's reply too: it goes to the asker once
/// and ends them all, or leaves them all open.
#[test]
fn a_persons_reply_ends_every_copy_of_an_ask_or_none() {
    let bus = Bus::new();
    let open = || open_askers(&bus, "t").len();
    ask_three(&bus, "one");
    let answer = reply_on(&bus, "t", None, ReplyEnds::WaitingForAPerson);
    assert_eq!(told(&answer), [Some("claude:lead")]);
    assert_eq!(answer.messages[0].closes, Some(vec![]));
    assert_eq!(open(), 3, "a question to agents is theirs to answer");
    let more = ask_copy(&bus, "one", "claude:d").expect("its ask is open");
    assert_eq!((more.hop, open()), (Some(1), 4));

    let answer = reply_on(&bus, "t", None, ReplyEnds::AskedByOthers);
    assert_eq!(told(&answer), [Some("claude:lead")]);
    assert_eq!(answer.messages[0].closes.as_ref().map(Vec::len), Some(4));
    assert_eq!(open(), 0);

    // One copy went to the person, so the person's reply answers the ask.
    ask_copy(&bus, "two", "claude:a").unwrap();
    ask_copy(&bus, "two", "developer").unwrap();
    ask_copy(&bus, "two", "claude:b").unwrap();
    let answer = reply_on(&bus, "t", None, ReplyEnds::WaitingForAPerson);
    assert_eq!(told(&answer), [Some("claude:lead")]);
    assert_eq!(answer.messages[0].closes.as_ref().map(Vec::len), Some(3));
    assert_eq!(open(), 0);
    assert_eq!(thread_status(&bus, "t"), "answered");
    let late = ask_copy(&bus, "two", "claude:late").unwrap_err();
    assert!(late.message().starts_with("ask_ended:"));
}

/// The app goes on showing the ask that is left, whichever copy of the other one ended last.
#[test]
fn the_ask_that_still_waits_is_known_when_every_copy_of_another_is_withdrawn() {
    let bus = Bus::new();
    ask_copy(&bus, "one", "claude:a").unwrap();
    let left = ask_on(&bus, "claude:two", "t");
    ask_copy(&bus, "one", "claude:b").unwrap();
    let done = withdraw_on(&bus, MessageOrigin::Agent, "claude:lead", "t");
    let waiting: Vec<_> = done
        .messages
        .iter()
        .map(|row| asks::still_waiting(&bus.lanes(), row).map(|(ask, newer)| (ask.seq, newer)))
        .collect();
    assert_eq!(
        waiting,
        [Some((left.seq, false)), Some((left.seq, true))],
        "the last row ends the copy the app shows"
    );
}

/// An ask posted without a key is a thread of its own, listed as `msg-<seq>`.
#[test]
fn an_ask_without_a_thread_key_is_answered_and_withdrawn_by_the_key_the_inbox_lists() {
    let bus = Bus::new();
    let ask = || {
        let asked = post_peer_message(
            bus.repo(),
            MessageOrigin::Agent,
            "claude:one",
            None,
            None,
            "ask",
            "which one?",
            None,
            None,
            1,
            DEFAULT_MAX_HOPS,
        )
        .unwrap();
        thread_of(&asked)
    };
    let thread = ask();
    let answer = answer_on(&bus, "claude:two", &thread);
    assert!(answer.open_ask);
    assert_eq!(answer.messages[0].to_agent.as_deref(), Some("claude:one"));
    assert_eq!(thread_status(&bus, &thread), "answered");

    let thread = ask();
    let done = withdraw_on(&bus, MessageOrigin::Person, "user", &thread);
    assert_eq!(done.withdrawn.len(), 1);
    assert_eq!(thread_status(&bus, &thread), "withdrawn");
}

/// What the app shows for a thread follows the asks that are left on it.
#[test]
fn the_ask_that_still_waits_is_known_when_another_ends() {
    let bus = Bus::new();
    let waiting = |row: &AgentBusMessage| {
        asks::still_waiting(&bus.lanes(), row).map(|(ask, ended_newer)| (ask.seq, ended_newer))
    };
    let older = ask_on(&bus, "claude:one", "t");
    let newer = ask_on(&bus, "claude:two", "t");
    ask_on(&bus, "claude:three", "elsewhere");
    let note = bus.post("claude:four", "claude:one", "t");
    assert_eq!(waiting(&note), None, "a note ends no ask");

    let done = withdraw_on(&bus, MessageOrigin::Agent, "claude:two", "t");
    assert_eq!(done.messages[0].closes, Some(vec![newer.seq]));
    assert_eq!(waiting(&done.messages[0]), Some((older.seq, true)));
    // A person is not told of their own question, so nothing is to be shown again when it ends.
    let own = person_asks(&bus, None, "t");
    let done = withdraw_on(&bus, MessageOrigin::Agent, "claude:one", "t");
    assert_eq!(waiting(&done.messages[0]), None);
    let older = ask_on(&bus, "claude:one", "t");
    let newer = person_asks(&bus, None, "t");
    assert!(newer.closes.is_some_and(|seqs| seqs.contains(&own.seq)));
    let ended = post_peer_message(
        bus.repo(),
        MessageOrigin::Agent,
        "claude:four",
        Some("developer"),
        Some("t"),
        "reply",
        "done",
        None,
        None,
        1,
        DEFAULT_MAX_HOPS,
    )
    .unwrap();
    assert_eq!(ended.closes, Some(vec![newer.seq]));
    assert_eq!(waiting(&ended), Some((older.seq, false)));
    person_asks(&bus, None, "t");
    let answer = reply_on(&bus, "t", None, ReplyEnds::WaitingForAPerson);
    assert_eq!(waiting(&answer.messages[0]), None);
    assert_eq!(open_askers(&bus, "t"), ["developer"]);
}

/// An asker reads its inbox by the job it asked for, so the answer has to carry that one.
#[test]
fn an_answer_carries_the_job_of_the_ask_it_answers() {
    let bus = Bus::new();
    let on_job = |job: Option<&str>| MessageLabels {
        job_id: job.map(str::to_string),
        ..MessageLabels::default()
    };
    for (from, job) in [
        ("claude:one", Some("build")),
        ("claude:two", Some("docs")),
        ("claude:three", None),
    ] {
        post_labelled_message(
            bus.repo(),
            MessageOrigin::Agent,
            from,
            None,
            Some("t"),
            "ask",
            "which one?",
            None,
            None,
            None,
            1,
            DEFAULT_MAX_HOPS,
            on_job(job),
        )
        .unwrap();
    }
    let answer = answer_open_ask(
        bus.repo(),
        MessageOrigin::Agent,
        "claude:four",
        "t",
        "this one",
        on_job(Some("review")),
    )
    .unwrap();
    let mut jobs: Vec<(&str, &str)> = answer
        .messages
        .iter()
        .map(|m| (m.to_agent.as_deref().unwrap(), m.job_id.as_deref().unwrap()))
        .collect();
    jobs.sort_unstable();
    assert_eq!(
        jobs,
        [
            ("claude:one", "build"),
            ("claude:three", "review"),
            ("claude:two", "docs"),
        ]
    );
}

/// The withdrawal of asks of one job is about that job. Of several it names none, since a row has
/// room for one and the others' readers would not find it.
#[test]
fn a_withdrawal_names_the_job_of_the_asks_when_that_is_one() {
    let bus = Bus::new();
    for (thread, jobs, named) in [
        ("one", ["build", "build"], Some("build")),
        ("two", ["build", "docs"], None),
    ] {
        for (from, job) in ["claude:one", "claude:two"].into_iter().zip(jobs) {
            post_labelled_message(
                bus.repo(),
                MessageOrigin::Agent,
                from,
                None,
                Some(thread),
                "ask",
                "which one?",
                None,
                None,
                None,
                1,
                DEFAULT_MAX_HOPS,
                MessageLabels {
                    job_id: Some(job.into()),
                    ..MessageLabels::default()
                },
            )
            .unwrap();
        }
        let done = withdraw_on(&bus, MessageOrigin::Person, "user", thread);
        assert_eq!(done.withdrawn.len(), 2);
        assert_eq!(done.messages[0].job_id.as_deref(), named, "{thread}");
    }
}

/// An ask without a thread key is listed under `msg-<seq>`, and is answered and withdrawn there.
#[test]
fn an_ask_without_a_thread_key_is_answered_and_withdrawn_where_it_is_listed() {
    let bus = Bus::new();
    let ask = || {
        let asked = post_peer_message(
            bus.repo(),
            MessageOrigin::Agent,
            "claude:one",
            None,
            None,
            "ask",
            "which one?",
            None,
            None,
            1,
            DEFAULT_MAX_HOPS,
        )
        .unwrap();
        assert_eq!(asked.thread_key, None);
        (asked.seq, format!("msg-{}", asked.seq))
    };
    let (_, thread) = ask();
    assert_eq!(thread_status(&bus, &thread), "open");
    let answer = answer_on(&bus, "claude:two", &thread);
    assert!(answer.open_ask);
    assert_eq!(answer.messages[0].to_agent.as_deref(), Some("claude:one"));
    assert_eq!(answer.messages[0].hop, Some(2), "one past the ask");
    assert_eq!(thread_status(&bus, &thread), "answered");

    let (seq, thread) = ask();
    let done = withdraw_on(&bus, MessageOrigin::Person, "user", &thread);
    assert_eq!(done.withdrawn[0].seq, seq);
    assert_eq!(thread_status(&bus, &thread), "withdrawn");
}

/// A claims file over its cap is one no reader takes, so a write that would make one is refused
/// and the file that is there goes on working.
#[test]
fn claims_that_do_not_fit_are_refused_and_the_file_stays_readable() {
    let bus = Bus::new();
    let long = |tag: &str, n: usize| format!("{tag}/{n:03}/{}", "f".repeat(480));
    let lane = |id: &str, items: usize| AgentLaneClaim {
        agent_id: id.into(),
        branch: "main".into(),
        worktree_path: None,
        sparse_cone: Vec::new(),
        claimed_files: (0..items).map(|n| long(id, n)).collect(),
        claimed_symbols: Vec::new(),
        file_symbols: BTreeMap::new(),
        updated_at_ms: now_epoch_ms(),
        expires_at_ms: None,
        owner_pid: None,
        owner_proc_start_ns: None,
        owner_proc_identity: None,
        session_id: None,
        handed_over_files: Vec::new(),
        handed_over_symbols: Vec::new(),
    };
    let mut state = ClaimsState {
        lanes: vec![lane("claude:giver", MAX_CLAIMED_ITEMS)],
        ..ClaimsState::default()
    };
    let bytes = |state: &ClaimsState| serde_json::to_vec_pretty(state).unwrap();
    let mut size = MAX_CLAIMED_ITEMS;
    while size > 8 {
        state
            .lanes
            .push(lane(&format!("claude:{:03}", state.lanes.len()), size));
        if bytes(&state).len() as u64 > STATE_FILE_CAP {
            state.lanes.pop();
            size /= 2;
        }
    }
    let full = bytes(&state);
    let path = bus.lanes().join(CLAIMS_FILE);
    fs::write(&path, &full).unwrap();

    let files = state.lanes[0].claimed_files.clone();
    let refused = transfer_claims_atomic(
        bus.repo(),
        "claude:giver",
        "claude:taker",
        &files,
        &[],
        None,
        false,
    )
    .unwrap_err();
    assert!(refused.message().starts_with("bus_file_full:"));
    assert_eq!(fs::read(&path).unwrap(), full);
    assert!(release_lane(bus.repo(), "claude:001").unwrap());
    transfer_claims_atomic(
        bus.repo(),
        "claude:giver",
        "claude:taker",
        &files,
        &[],
        None,
        false,
    )
    .expect("there is room again");
}

fn claim_file(bus: &Bus, agent: &str, file: &str) {
    register_or_update_lane(bus.repo(), agent, "main", None, &[], &[file.into()], &[]).unwrap();
}

fn claimed(bus: &Bus) -> Vec<(String, Vec<String>)> {
    list_lanes(bus.repo())
        .unwrap()
        .into_iter()
        .map(|l| (l.agent_id, l.claimed_files))
        .collect()
}

#[test]
fn a_transfer_takes_the_file_from_whichever_lane_of_a_renamed_peer_has_it() {
    let bus = Bus::new();
    for id in ["claude:a", "claude:b"] {
        claim_file(&bus, id, &format!("src/{}.rs", &id[7..]));
        register(
            &bus,
            PeerUpsert {
                peer_id: Some(id.into()),
                ..session(SID_A)
            },
        )
        .unwrap();
    }
    let moved = transfer_claims_atomic(
        bus.repo(),
        "claude:b",
        "claude:taker",
        &["src/b.rs".into()],
        &[],
        None,
        false,
    )
    .unwrap();
    assert_eq!(
        claimed(&bus),
        [
            ("claude:a".to_string(), vec!["src/a.rs".to_string()]),
            ("claude:taker".to_string(), vec!["src/b.rs".to_string()]),
        ]
    );
    assert_eq!(moved.from_lane_remaining.unwrap().agent_id, "claude:a");
}

#[test]
fn a_transfer_leaves_the_lane_of_another_providers_session_with_the_same_id() {
    let bus = Bus::new();
    for provider in ["codex", "cursor"] {
        register(&bus, of_provider(provider, "shared")).unwrap();
        claim_file(&bus, &format!("{provider}:shared"), "src/a.rs");
    }
    transfer_claims_atomic(
        bus.repo(),
        "cursor:shared",
        "claude:taker",
        &["src/a.rs".into()],
        &[],
        None,
        false,
    )
    .unwrap();
    let holders: Vec<String> = claimed(&bus).into_iter().map(|(id, _)| id).collect();
    assert_eq!(holders, ["claude:taker", "codex:shared"]);

    // Nor is that lane the one that receives.
    transfer_claims_atomic(
        bus.repo(),
        "claude:taker",
        "cursor:shared",
        &["src/a.rs".into()],
        &[],
        None,
        false,
    )
    .unwrap();
    let holders: Vec<String> = claimed(&bus).into_iter().map(|(id, _)| id).collect();
    assert_eq!(holders, ["codex:shared", "cursor:shared"]);
}

/// Its own id, or the one its session gave it: a renamed peer's lane can be under either.
#[test]
fn a_transfer_leaves_the_lane_that_another_providers_peer_had_before_it_was_renamed() {
    for first in ["codex:early", "codex:shared"] {
        let bus = Bus::new();
        for id in [first, "codex:worker"] {
            let named = PeerUpsert {
                peer_id: Some(id.into()),
                ..of_provider("codex", "shared")
            };
            assert_eq!(register(&bus, named).unwrap().peer_id, id);
            if id == first {
                claim_file(&bus, first, "src/a.rs");
            }
        }
        register(&bus, of_provider("cursor", "shared")).unwrap();
        claim_file(&bus, "cursor:shared", "src/a.rs");
        let gives = |from: &str, to: &str| {
            let files = ["src/a.rs".to_string()];
            transfer_claims_atomic(bus.repo(), from, to, &files, &[], None, false).unwrap();
            let holders = claimed(&bus).into_iter().map(|(id, _)| id);
            holders.collect::<Vec<_>>()
        };
        assert_eq!(
            gives("cursor:shared", "claude:taker"),
            ["claude:taker", first]
        );
        // The peer itself still gives away what it holds there.
        assert_eq!(gives("codex:worker", "claude:taker"), ["claude:taker"]);
    }
}

/// The lane of a peer that was renamed since is under its earlier id, and still its own.
#[test]
fn a_transfer_leaves_the_lane_another_providers_peer_has_under_its_earlier_id() {
    let bus = Bus::new();
    for (provider, id) in [
        ("codex", "zz-codex"),
        ("codex", "codex:worker"),
        ("cursor", "cursor:shared"),
    ] {
        register(
            &bus,
            PeerUpsert {
                peer_id: Some(id.into()),
                ..of_provider(provider, "shared")
            },
        )
        .unwrap();
        if id != "codex:worker" {
            claim_file(&bus, id, "src/a.rs");
        }
    }
    let holders = || -> Vec<String> { claimed(&bus).into_iter().map(|(id, _)| id).collect() };
    assert_eq!(holders(), ["cursor:shared", "zz-codex"]);
    let give = |from: &str, to: &str| {
        transfer_claims_atomic(bus.repo(), from, to, &["src/a.rs".into()], &[], None, false)
            .unwrap();
    };
    give("cursor:shared", "claude:taker");
    assert_eq!(holders(), ["claude:taker", "zz-codex"]);
    give("claude:taker", "cursor:shared");
    assert_eq!(holders(), ["cursor:shared", "zz-codex"]);
    // Its own peer still gives away what is in it.
    give("codex:worker", "claude:taker");
    assert_eq!(holders(), ["claude:taker", "cursor:shared"]);
}

/// Fills the handoffs file until `room` bytes are free: the oldest record is `first`, and
/// all others are `rest`.
fn fill_handoffs(bus: &Bus, first: HandoffStatus, rest: HandoffStatus, room: usize) {
    bus.offer("h-seed", "claude:b", None).unwrap();
    let path = bus.lanes().join(HANDOFFS_FILE);
    let mut state: HandoffsState = read_json_bounded(&path, STATE_FILE_CAP).unwrap();
    let seed = state.handoffs.remove(0);
    let bytes = |state: &HandoffsState| serde_json::to_vec_pretty(state).unwrap();
    let limit = STATE_FILE_CAP as usize - room;
    // The steps of one record, cut in half whenever another does not fit. An update posts no steps,
    // so the row it posts stays within the bus's own limit.
    let mut items = 128;
    while items > 0 {
        let n = state.handoffs.len();
        let step = |i: usize| format!("{i:03} {}", "s".repeat(480));
        state.handoffs.push(AgentWorkHandoff {
            handoff_id: format!("h-{n:03}"),
            thread_key: format!("handoff-h-{n:03}"),
            status: if n == 0 { first } else { rest },
            steps: (0..items).map(step).collect(),
            updated_at_ms: seed.updated_at_ms - 1_000 + n as u64,
            ..seed.clone()
        });
        if bytes(&state).len() > limit {
            state.handoffs.pop();
            items /= 2;
        }
    }
    assert!(state.handoffs.len() < MAX_HANDOFFS, "full by its size only");
    // The rest of it goes into the summary of the last one.
    let rest = limit - bytes(&state).len();
    if let Some(last) = state.handoffs.last_mut() {
        last.summary.push_str(&"s".repeat(rest));
    }
    fs::write(&path, bytes(&state)).unwrap();
}

/// A handoffs file full of ended ones gives the oldest of those up, however few there are. One that
/// is open stays, also when it is older than all of them.
#[test]
fn a_handoffs_file_full_of_ended_ones_takes_a_new_offer() {
    let bus = Bus::new();
    fill_handoffs(&bus, HandoffStatus::Accepted, HandoffStatus::Completed, 100);
    let ids = || -> Vec<String> {
        let state: HandoffsState =
            read_json_bounded(&bus.lanes().join(HANDOFFS_FILE), STATE_FILE_CAP).unwrap();
        state.handoffs.into_iter().map(|h| h.handoff_id).collect()
    };
    let before = ids();
    bus.offer("h-new", "claude:b", None).expect("ended ones go");
    let after = ids();
    assert_eq!(after[0], before[0], "the open one stays");
    assert_eq!(
        after[1..after.len() - 1],
        before[2..],
        "only the oldest goes"
    );
    assert_eq!(after.last().map(String::as_str), Some("h-new"));
    let threads = read_messages(bus.repo(), None, 0).unwrap().messages;
    assert!(threads.iter().any(|m| m.body.contains("h-new")));
}

/// A handoffs file full of open ones refuses an offer, or an end it has no room for, before anybody
/// hears of it. Ending one with a few words makes room.
#[test]
fn a_handoffs_file_full_of_open_ones_refuses_and_posts_nothing() {
    let bus = Bus::new();
    fill_handoffs(&bus, HandoffStatus::Accepted, HandoffStatus::Accepted, 400);
    let files =
        || [MESSAGES_FILE, HANDOFFS_FILE].map(|file| fs::read(bus.lanes().join(file)).unwrap());
    let end = |summary: &str| {
        transition_work_handoff(
            bus.repo(),
            MessageOrigin::Agent,
            "claude:b",
            "h-001",
            HandoffStatus::Completed,
            Some(summary),
            None,
        )
    };
    let before = files();
    for refused in [
        bus.offer("h-new", "claude:b", None).unwrap_err(),
        end(&"s".repeat(4_000)).unwrap_err(),
    ] {
        assert!(refused.message().starts_with("bus_file_full:"));
    }
    assert!(files() == before, "a refusal writes nothing");
    end("done").expect("there is room for a few words");
    bus.offer("h-new", "claude:b", None).expect("one has ended");
}

/// An offer leaves the room an open handoff needs to end, so a file that offers filled up is never
/// one that nothing can leave.
#[test]
fn a_file_that_offers_filled_can_still_end_one() {
    let bus = Bus::new();
    let room = HANDOFF_END_ROOM as usize;
    fill_handoffs(
        &bus,
        HandoffStatus::Accepted,
        HandoffStatus::Accepted,
        room + 5_000,
    );
    let mut n = 0;
    while bus.offer(&format!("h-more-{n}"), "claude:b", None).is_ok() {
        n += 1;
        assert!(n < 100, "the file never fills");
    }
    assert!(n > 0, "it was full to begin with");
    transition_work_handoff(
        bus.repo(),
        MessageOrigin::Agent,
        "claude:b",
        "h-001",
        HandoffStatus::Completed,
        Some(&"s".repeat(4_096)),
        None,
    )
    .expect("there is room for the longest summary");
    bus.offer("h-next", "claude:b", None)
        .expect("one has ended");
}

/// Offers as much as one message lets an offer say, and more in the fields only its record has.
fn long_offer(bus: &Bus, id: &str) -> AgentWorkHandoff {
    let long =
        |n: usize, tag: &str, len: usize| format!("{tag}/{n:03}/{}", tag[..1].repeat(len - 8));
    let some = |count: usize, tag: &str, len: usize| -> Vec<String> {
        (0..count).map(|n| long(n, tag, len)).collect()
    };
    create_work_handoff(
        bus.repo(),
        MessageOrigin::Agent,
        WorkHandoffOffer {
            handoff_id: Some(id.into()),
            title: "title".into(),
            // Each of these is stored as four bytes.
            summary: "\"".repeat(4_000),
            from_peer: "claude:lead".into(),
            to_peer: "claude:b".into(),
            files: some(40, "src", 60),
            symbols: some(64, "sym", 180),
            verification_commands: some(16, "run", 500),
            transfer_claims: true,
            ..Default::default()
        },
    )
    .expect("within the limits of an offer")
    .0
}

/// An update repeats the offer, and an offer may be larger than a message. It leaves out what does
/// not fit and says so, or nobody could take the offer or end it.
#[test]
fn an_offer_with_long_lists_can_be_taken_turned_down_and_taken_back() {
    let bus = Bus::new();
    crate::test_support::commit_at(bus.dir.path(), "base", 1_700_000_000, "a@b.test");
    let summary = "\\".repeat(4_096);
    let to = |id: &str, by: &str, next: HandoffStatus| {
        transition_work_handoff(
            bus.repo(),
            MessageOrigin::Agent,
            by,
            id,
            next,
            Some(&summary),
            None,
        )
        .expect("the offer can be moved")
    };
    for id in ["h-take", "h-no", "h-back"] {
        long_offer(&bus, id);
    }
    let lists = [
        ("files", 40),
        ("symbols", 64),
        ("acceptance", 0),
        ("verification_commands", 16),
        ("dirty_files_warning", 0),
    ];
    for (id, by, next) in [
        ("h-take", "claude:b", HandoffStatus::Accepted),
        ("h-take", "claude:b", HandoffStatus::InProgress),
        ("h-take", "claude:b", HandoffStatus::Completed),
        ("h-no", "claude:b", HandoffStatus::Declined),
        ("h-back", "claude:lead", HandoffStatus::Cancelled),
    ] {
        let (record, row) = to(id, by, next);
        assert_eq!((record.files.len(), record.symbols.len()), (40, 64));
        assert_eq!(record.result_summary.as_deref(), Some(summary.as_str()));
        let stored = serde_json::to_string(&row.body).unwrap().len() - 2;
        assert!(stored <= MAX_MESSAGE_BODY_BYTES, "{stored}");
        let body: serde_json::Value = serde_json::from_str(&row.body).expect("JSON");
        assert_eq!(body["handoff_id"], id);
        assert_eq!(body["status"], next.as_str());
        assert_eq!(body["from_peer"], "claude:lead");
        for (list, all) in lists {
            let shown = body[list].as_array().expect(list).len() as u64;
            let left_out = body["left_out"][list].as_u64().unwrap_or(0);
            assert_eq!(shown + left_out, all, "{id}: {list}");
        }
        for text in ["summary", "result_summary"] {
            let text = body[text].as_str().expect(text);
            assert!(text.ends_with("the handoff record has it in full]"));
        }
    }
}

/// An offer may hold a character that no message may, and its updates repeat the offer.
#[test]
fn an_offer_with_a_control_character_can_be_taken() {
    let bus = Bus::new();
    crate::test_support::commit_at(bus.dir.path(), "base", 1_700_000_000, "a@b.test");
    let summary = "one\u{7f}two";
    create_work_handoff(
        bus.repo(),
        MessageOrigin::Agent,
        WorkHandoffOffer {
            handoff_id: Some("h-1".into()),
            title: "title".into(),
            summary: summary.into(),
            from_peer: "claude:lead".into(),
            to_peer: "claude:b".into(),
            ..Default::default()
        },
    )
    .expect("the offer is taken");
    let (_, row) = transition_work_handoff(
        bus.repo(),
        MessageOrigin::Agent,
        "claude:b",
        "h-1",
        HandoffStatus::Accepted,
        None,
        None,
    )
    .expect("the offer can be moved");
    assert!(!row.body.contains('\u{7f}'));
    let body: serde_json::Value = serde_json::from_str(&row.body).expect("JSON");
    assert_eq!(body["summary"], summary);
}

/// An update that fits says everything, and nothing about what is left out.
#[test]
fn an_update_that_fits_repeats_the_whole_offer() {
    let bus = Bus::new();
    bus.offer("h-1", "claude:b", None).unwrap();
    let (record, row) = transition_work_handoff(
        bus.repo(),
        MessageOrigin::Agent,
        "claude:b",
        "h-1",
        HandoffStatus::Accepted,
        None,
        None,
    )
    .unwrap();
    let body: serde_json::Value = serde_json::from_str(&row.body).unwrap();
    assert_eq!(body["summary"], record.summary);
    assert!(body.get("left_out").is_none(), "{body}");
}

/// The claims an accepted handoff moves are moved only once the bus has taken the row that says so.
#[test]
fn an_accept_the_bus_refuses_moves_no_claims() {
    let bus = Bus::new();
    register_or_update_lane(
        bus.repo(),
        "claude:lead",
        "main",
        None,
        &[],
        &["src/a.rs".into()],
        &[],
    )
    .unwrap();
    create_work_handoff(
        bus.repo(),
        MessageOrigin::Agent,
        WorkHandoffOffer {
            handoff_id: Some("h-1".into()),
            title: "title".into(),
            summary: "summary".into(),
            from_peer: "claude:lead".into(),
            to_peer: "claude:b".into(),
            files: vec!["src/a.rs".into()],
            transfer_claims: true,
            ..Default::default()
        },
    )
    .unwrap();
    let accept = |origin: MessageOrigin, by: &str| {
        transition_work_handoff(
            bus.repo(),
            origin,
            by,
            "h-1",
            HandoffStatus::Accepted,
            None,
            None,
        )
    };
    let files = || [CLAIMS_FILE, HANDOFFS_FILE].map(|f| fs::read(bus.lanes().join(f)).unwrap());
    let before = files();
    // The row cannot be made: no message goes out under a name with a hidden character in it.
    assert!(accept(MessageOrigin::Person, "develo\u{200b}per").is_err());
    assert!(files() == before, "nothing moved");
    // The bus does not take it: its file is of another shape than this build knows.
    let messages = bus.lanes().join(MESSAGES_FILE);
    let good = fs::read(&messages).unwrap();
    fs::write(&messages, r#"{"version":1,"messages":"moved"}"#).unwrap();
    assert!(accept(MessageOrigin::Agent, "claude:b").is_err());
    assert!(files() == before, "nothing moved");

    fs::write(&messages, good).unwrap();
    accept(MessageOrigin::Agent, "claude:b").expect("the bus takes it");
    let lanes = list_lanes(bus.repo()).unwrap();
    assert_eq!(lanes.len(), 1, "{lanes:?}");
    assert_eq!(lanes[0].agent_id, "claude:b");
    assert_eq!(lanes[0].claimed_files, ["src/a.rs"]);
}

/// Which files its offerer had not committed is learned after a handoff was accepted. No room to
/// store that is no reason to call the accept refused: it was posted, and cannot be repeated.
#[test]
fn an_accept_stands_when_its_warning_does_not_fit_the_record() {
    let bus = Bus::new();
    let theirs = tempfile::tempdir().unwrap();
    let dirty: Vec<String> = (0..60)
        .map(|n| format!("{n:03}-{}.rs", "d".repeat(60)))
        .collect();
    for file in &dirty {
        fs::write(bus.dir.path().join(file), "changed\n").unwrap();
    }
    register_or_update_lane(
        bus.repo(),
        "claude:lead",
        "main",
        Some(bus.repo()),
        &[],
        &dirty,
        &[],
    )
    .unwrap();
    bus.offer("h-fill", "claude:c", None).unwrap();
    create_work_handoff(
        bus.repo(),
        MessageOrigin::Agent,
        WorkHandoffOffer {
            handoff_id: Some("h-1".into()),
            title: "title".into(),
            summary: "summary".into(),
            from_peer: "claude:lead".into(),
            to_peer: "claude:b".into(),
            worktree_path: Some(theirs.path().to_str().unwrap().into()),
            files: dirty.clone(),
            transfer_claims: true,
            ..Default::default()
        },
    )
    .unwrap();
    // Room for the accept, and not for the list.
    let path = bus.lanes().join(HANDOFFS_FILE);
    let mut state: HandoffsState = read_json_bounded(&path, STATE_FILE_CAP).unwrap();
    let used = serde_json::to_vec_pretty(&state).unwrap().len();
    let room = STATE_FILE_CAP as usize - used - 500;
    state.handoffs[0].summary.push_str(&"s".repeat(room));
    fs::write(&path, serde_json::to_vec_pretty(&state).unwrap()).unwrap();

    let accepted = transition_work_handoff(
        bus.repo(),
        MessageOrigin::Agent,
        "claude:b",
        "h-1",
        HandoffStatus::Accepted,
        None,
        None,
    );
    let (answer, _) = accepted.expect("it was accepted");
    assert_eq!(answer.dirty_files_warning, dirty, "the caller is warned");
    let stored = get_work_handoff(bus.repo(), "h-1").unwrap().unwrap();
    assert_eq!(stored.status, HandoffStatus::Accepted);
    assert!(stored.dirty_files_warning.is_empty(), "it did not fit");
    assert_eq!(list_lanes(bus.repo()).unwrap()[0].agent_id, "claude:b");
}

/// The offerer has been told of the accept by the time the file-claims log is written, so a log
/// that cannot be written is a warning, not a refusal the caller would answer by accepting again.
#[test]
fn an_accept_stands_when_the_file_claims_log_cannot_be_written() {
    let bus = Bus::new();
    let files = vec!["src/a.rs".to_string()];
    register_or_update_lane(
        bus.repo(),
        "claude:lead",
        "main",
        Some(bus.repo()),
        &[],
        &files,
        &[],
    )
    .unwrap();
    create_work_handoff(
        bus.repo(),
        MessageOrigin::Agent,
        WorkHandoffOffer {
            handoff_id: Some("h-1".into()),
            title: "title".into(),
            summary: "summary".into(),
            from_peer: "claude:lead".into(),
            to_peer: "claude:b".into(),
            files,
            transfer_claims: true,
            ..Default::default()
        },
    )
    .unwrap();
    let log = bus.lanes().parent().unwrap().join("file-claims.jsonl");
    let _ = fs::remove_file(&log);
    fs::create_dir(&log).unwrap();

    let accepted = transition_work_handoff(
        bus.repo(),
        MessageOrigin::Agent,
        "claude:b",
        "h-1",
        HandoffStatus::Accepted,
        None,
        None,
    );
    let (answer, _) = accepted.expect("it was accepted");
    let warned = |h: &AgentWorkHandoff| {
        let mut lines = h.dirty_files_warning.iter();
        lines.any(|w| w.contains("file-claims log could not be updated"))
    };
    assert!(warned(&answer), "the caller is warned");
    let stored = get_work_handoff(bus.repo(), "h-1").unwrap().unwrap();
    assert_eq!(stored.status, HandoffStatus::Accepted);
    assert!(warned(&stored));
    assert_eq!(list_lanes(bus.repo()).unwrap()[0].agent_id, "claude:b");
}

/// A record that ended gives way to a newer one while its offer is still on the bus. The handoff
/// stays ended, and its id used. The offer of one that only the clock ended stays on the bus: a
/// late result still has to find it.
#[test]
fn a_handoff_whose_record_made_room_does_not_open_again() {
    let bus = Bus::new();
    bus.offer("h-no", "claude:b", None).unwrap();
    bus.offer("h-done", "claude:b", None).unwrap();
    bus.offer("h-late", "claude:b", Some(now_epoch_ms() - 1))
        .unwrap();
    let to = |origin, by: &str, id: &str, next| {
        transition_work_handoff(bus.repo(), origin, by, id, next, None, None).unwrap()
    };
    let agent = MessageOrigin::Agent;
    to(agent, "claude:b", "h-no", HandoffStatus::Declined);
    let person = MessageOrigin::Person;
    to(person, "developer", "h-done", HandoffStatus::Accepted);
    to(person, "developer", "h-done", HandoffStatus::Completed);
    bus.offer("h-live", "claude:b", None).unwrap();

    let path = bus.lanes().join(HANDOFFS_FILE);
    let mut state: HandoffsState = read_json_bounded(&path, STATE_FILE_CAP).unwrap();
    let live = state.handoffs.last().unwrap().clone();
    while state.handoffs.len() < MAX_HANDOFFS {
        let id = format!("h-{}", state.handoffs.len());
        state.handoffs.push(AgentWorkHandoff {
            thread_key: format!("handoff-{id}"),
            handoff_id: id,
            ..live.clone()
        });
    }
    fs::write(&path, serde_json::to_vec_pretty(&state).unwrap()).unwrap();
    for n in 0..3 {
        bus.offer(&format!("h-new-{n}"), "claude:b", None).unwrap();
    }
    for id in ["h-no", "h-done", "h-late"] {
        assert!(get_work_handoff(bus.repo(), id).unwrap().is_none(), "{id}");
        assert!(bus.offer(id, "claude:b", None).is_err(), "{id} was used");
        assert!(get_work_handoff(bus.repo(), id).unwrap().is_none(), "{id}");
    }

    let open = || -> Vec<String> {
        crate::engine::handoff::open_handoffs(bus.repo())
            .unwrap()
            .iter()
            .map(crate::engine::handoff::OpenHandoff::handoff_id)
            .collect()
    };
    let expected = ["h-live", "h-new-0", "h-new-1", "h-new-2"];
    assert_eq!(open(), expected);
    let ended = terminal_handoff_threads(&bus.lanes());
    let rows = read_messages(bus.repo(), None, 0).unwrap().messages;
    let pinned = pinned_message_seqs(&rows, u64::MAX, &ended);
    let pinned: Vec<&str> = rows
        .iter()
        .filter(|m| pinned.contains(&m.seq))
        .map(|m| m.msg_id.as_deref().unwrap())
        .collect();
    assert_eq!(pinned, [&["h-late"], &expected[..]].concat());
    let status = |id: &str| -> String {
        list_inbox_threads(bus.repo(), None, None)
            .unwrap()
            .into_iter()
            .find(|t| t.thread_key == format!("handoff-{id}"))
            .unwrap()
            .status
    };
    assert_eq!(
        ["h-no", "h-done", "h-late"].map(status),
        ["withdrawn", "answered", "withdrawn"]
    );
    let ended = |id: &str| handoff_status(bus.repo(), id).unwrap();
    assert_eq!(ended("h-no"), Some(HandoffStatus::Declined));
    assert_eq!(ended("h-late"), Some(HandoffStatus::Cancelled));
    assert_eq!(ended("h-live"), Some(HandoffStatus::Offered));
    assert_eq!(ended("h-unknown"), None);

    // Anybody can write that a handoff ended. That does not end it.
    post_peer_message(
        bus.repo(),
        MessageOrigin::Agent,
        "claude:c",
        None,
        Some("handoff-h-live"),
        crate::engine::handoff::HANDOFF_UPDATE_KIND,
        r#"{"handoff_id":"h-live","status":"cancelled"}"#,
        None,
        None,
        1,
        DEFAULT_MAX_HOPS,
    )
    .unwrap();
    assert_eq!(open(), expected);
}

/// The clock closed the offer and its record made room, and then its addressee reports. The offerer
/// reads what came of it, as it would with the record there.
#[test]
fn a_result_ends_a_dropped_handoff_that_only_the_clock_had_closed() {
    let bus = Bus::new();
    bus.offer("h-late", "claude:b", Some(now_epoch_ms() - 1))
        .unwrap();
    bus.offer("h-no", "claude:b", None).unwrap();
    let mut state = bus.read(HANDOFFS_FILE);
    state["handoffs"] = serde_json::json!([]);
    state["dropped"] = serde_json::json!([
        {"handoff_id": "h-late", "status": "cancelled", "by_clock": true},
        {"handoff_id": "h-no", "status": "declined"},
    ]);
    bus.write(HANDOFFS_FILE, &state);
    let report = |id: &str, status: HandoffStatus| {
        let recorded =
            record_handoff_result(bus.repo(), id, status, None, None, ResultCheck::default());
        assert!(recorded.unwrap().is_none(), "there is no record");
        handoff_status(bus.repo(), id).unwrap().unwrap()
    };
    assert_eq!(
        report("h-late", HandoffStatus::Blocked),
        HandoffStatus::Cancelled,
        "work that may go on ends nothing"
    );
    assert_eq!(
        report("h-late", HandoffStatus::Completed),
        HandoffStatus::Completed
    );
    assert_eq!(thread_status(&bus, "handoff-h-late"), "answered");
    assert!(terminal_handoff_threads(&bus.lanes()).contains("handoff-h-late"));
    // It ended now, and so did the one its addressee had declined.
    assert_eq!(
        report("h-late", HandoffStatus::Failed),
        HandoffStatus::Completed
    );
    assert_eq!(
        report("h-no", HandoffStatus::Completed),
        HandoffStatus::Declined
    );
}

/// The list of dropped handoffs is bounded. One whose offer is still on the bus is not the one to
/// go, however old: its offer would be open again.
#[test]
fn a_dropped_handoff_is_remembered_while_its_offer_is_on_the_bus() {
    let bus = Bus::new();
    bus.offer("h-old", "claude:b", Some(now_epoch_ms() - 1))
        .unwrap();
    let path = bus.lanes().join(HANDOFFS_FILE);
    let mut state: HandoffsState = read_json_bounded(&path, STATE_FILE_CAP).unwrap();
    let old = state.handoffs.remove(0);
    state.dropped = (0..MAX_DROPPED_HANDOFFS)
        .map(|n| DroppedHandoff {
            handoff_id: if n == 0 {
                "h-old".into()
            } else {
                format!("d-{n}")
            },
            status: HandoffStatus::Cancelled,
            by_clock: n == 0,
        })
        .collect();
    state.handoffs = (0..MAX_HANDOFFS)
        .map(|n| AgentWorkHandoff {
            handoff_id: format!("h-{n}"),
            thread_key: format!("handoff-h-{n}"),
            status: HandoffStatus::Completed,
            ..old.clone()
        })
        .collect();
    fs::write(&path, serde_json::to_vec_pretty(&state).unwrap()).unwrap();

    bus.offer("h-new", "claude:b", None).unwrap();
    let stands = |id: &str| handoff_status(bus.repo(), id).unwrap();
    assert_eq!(stands("h-old"), Some(HandoffStatus::Cancelled));
    assert_eq!(stands("d-1"), None, "the oldest without an offer went");
    assert_eq!(stands("d-2"), Some(HandoffStatus::Cancelled));
    assert_eq!(thread_status(&bus, "handoff-h-old"), "withdrawn");
}

/// A reader that has to answer in time waits for the bus no longer than it may, whether another
/// process holds it or this one does. Afterwards the thread waits as before.
#[test]
fn a_reader_with_a_deadline_gives_up_on_a_bus_that_stays_locked() {
    let bus = Bus::new();
    let lanes = bus.lanes();
    let read = || {
        let started = Instant::now();
        let until = started + Duration::from_millis(100);
        let read = waiting_for_bus_until(until, || with_bus_lock(&lanes, true, || Ok(())));
        (read.is_ok(), started.elapsed() < BUS_LOCK_TIMEOUT / 2)
    };
    assert_eq!(read(), (true, true), "a free bus is read");
    let file = exclusive_file_lock(&lanes.join(BUS_LOCK_FILE), Duration::ZERO, "test").unwrap();
    assert_eq!(read(), (false, true), "another process has it");
    drop(file);
    let in_process = bus_lock_for(&lanes);
    let held = in_process.lock().unwrap();
    let (got_it, in_time) = std::thread::scope(|s| s.spawn(read).join().unwrap());
    assert_eq!((got_it, in_time), (false, true), "this process has it");
    drop(held);
    assert_eq!(bus_lock_wait(), BUS_LOCK_TIMEOUT);
}
