// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Limited handoffs and results held to the handoff's record, through the tool dispatcher.

use super::a2a::{refuse_limited_write, StandInProcess, TestAncestor};
use super::a2a_identity_tests::Agent;
use super::a2a_tests::trusted_git_repo;
use super::handle_tool_call;
use crate::engine::agent_bus::{create_work_handoff, transition_work_handoff_as, upsert_peer};
use crate::engine::agent_bus::{get_work_handoff, post_thread_message, AgentWorkHandoff};
use crate::engine::agent_bus::{list_lanes, AuthorityRequest, HandoffActor, HandoffStatus};
use crate::engine::agent_bus::{read_thread_messages, MessageOrigin, PeerUpsert, WorkHandoffOffer};
use crate::test_support::{env, git_in, git_stdout};
use serde_json::{json, Value};

const LEAD_SID: &str = "aaaaaaaa-1111-4111-8111-111111111111";
const WORKER_SID: &str = "bbbbbbbb-2222-4222-8222-222222222222";
const THIRD_SID: &str = "cccccccc-3333-4333-8333-333333333333";

struct Team {
    dir: tempfile::TempDir,
    repo: String,
    lead: Agent,
    worker: Agent,
    third: Agent,
}

impl Team {
    /// Three agents, each its own process.
    fn new() -> Self {
        let (dir, repo) = trusted_git_repo();
        let join = |sid: &str, role: &str| Agent::join(&repo, sid, json!({"role": role}));
        let lead = join(LEAD_SID, "lead");
        let worker = join(WORKER_SID, "builder");
        let third = join(THIRD_SID, "builder");
        Self {
            dir,
            repo,
            lead,
            worker,
            third,
        }
    }

    fn offer(&self, by: &Agent, to: &str, id: &str, extra: Value) -> Result<Value, String> {
        let mut args = json!({
            "repo_path": self.repo, "from_peer": by.peer_id, "to_peer": to,
            "title": "Finish the parser", "acceptance": ["parser tests pass"], "handoff_id": id,
        });
        for (key, value) in extra.as_object().unwrap() {
            args[key] = value.clone();
        }
        by.try_call("waylode_agent_handoff", args)
    }

    fn act(&self, by: &Agent, action: &str, id: &str) -> Result<Value, String> {
        by.try_call("waylode_agent_handoff", self.step(by, action, id))
    }

    fn step(&self, by: &Agent, action: &str, id: &str) -> Value {
        json!({
            "repo_path": self.repo, "action": action, "handoff_id": id, "actor_peer": by.peer_id,
            "result_summary": "as far as it goes",
        })
    }

    fn record(&self, id: &str) -> AgentWorkHandoff {
        get_work_handoff(&self.repo, id).unwrap().expect("a record")
    }

    fn results_on(&self, id: &str) -> usize {
        let thread = format!("handoff-{id}");
        let rows = read_thread_messages(&self.repo, Some(&thread), None, 0).unwrap();
        rows.messages.iter().filter(|m| m.kind == "result").count()
    }

    fn commit(&self, text: &str) -> String {
        std::fs::write(self.dir.path().join("work.txt"), text).unwrap();
        git_in(self.dir.path(), &["add", "work.txt"]);
        git_in(self.dir.path(), &["commit", "-q", "-m", text]);
        self.head()
    }

    fn head(&self) -> String {
        git_stdout(self.dir.path(), &["rev-parse", "HEAD"])
            .trim()
            .to_string()
    }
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
fn a_limited_offer_says_where_its_limits_hold_and_an_open_one_says_nothing() {
    no_named_session!();
    let team = Team::new();
    let (lead, worker) = (&team.lead, &team.worker.peer_id);
    let limits = json!({"authority_paths": ["src/", "docs/*.md"], "authority_ttl_minutes": 30});
    let offered = team.offer(lead, worker, "ho-1", limits).unwrap();
    assert_eq!(
        offered["handoff"]["authority"]["paths"],
        json!(["src", "docs/*.md"])
    );
    assert_eq!(
        offered["envelope"]["authority"],
        offered["handoff"]["authority"]
    );
    let enforcement = offered["authority_enforcement"].to_string();
    for said in [
        "Claude Code, Codex and Cursor",
        "shell commands",
        "Antigravity",
        "waylode_worktree_merge",
        "waylode_land_proposals",
        "older",
        "gets 24 hours from the offer",
    ] {
        assert!(enforcement.contains(said), "{said}: {enforcement}");
    }
    let open = team.offer(lead, worker, "ho-2", json!({})).unwrap();
    assert_eq!(open["authority_enforcement"], Value::Null);
    assert!(open["handoff"].get("authority").is_none(), "{open}");

    for wrong in [
        json!({"authority_paths": ["/etc"]}),
        json!({"authority_paths": ["../up"]}),
        json!({"authority_paths": [".git/hooks"]}),
        json!({"authority_ttl_minutes": 30}),
        json!({"authority_paths": ["src"], "authority_ttl_minutes": 0}),
        json!({"authority_paths": ["src"], "authority_ttl_minutes": 10_081}),
    ] {
        let refused = team.offer(lead, worker, "ho-3", wrong.clone());
        assert!(refused.is_err(), "{wrong}");
    }
    assert_eq!(get_work_handoff(&team.repo, "ho-3").unwrap(), None);
}

#[test]
fn a_limited_handoff_needs_a_receiver_its_process_proves_and_only_that_one_ends_it() {
    no_named_session!();
    let team = Team::new();
    let limits = json!({"authority_paths": ["src"]});
    team.offer(&team.lead, &team.worker.peer_id, "ho-1", limits)
        .unwrap();
    team.act(&team.worker, "accept", "ho-1").unwrap();
    let record = team.record("ho-1");
    assert_eq!(record.accepted_session.as_deref(), Some(WORKER_SID));
    assert_eq!(record.accepted_by.as_ref(), Some(&team.worker.peer_id));

    let other = team.act(&team.third, "fail", "ho-1").unwrap_err();
    assert!(other.contains("addressed"), "{other}");
    {
        let _nobody = TestAncestor::none();
        let step = team.step(&team.worker, "fail", "ho-1");
        let why = handle_tool_call("waylode_agent_handoff", &step).unwrap_err();
        assert!(why.contains("sender_spoof_refused"), "{why}");
    }
    assert_eq!(team.results_on("ho-1"), 0, "a refused result posts nothing");
    team.act(&team.worker, "fail", "ho-1").unwrap();
    let record = team.record("ho-1");
    assert_eq!(record.status.as_str(), "failed");
    assert_eq!(record.closed_by_proven, Some(true));
    assert_eq!(team.results_on("ho-1"), 1);
}

/// A caller nothing is known of is taken at its word elsewhere. Not for a limited handoff.
#[test]
fn a_name_alone_neither_accepts_nor_ends_a_limited_handoff() {
    no_named_session!();
    let team = Team::new();
    let quiet = json!({
        "repo_path": team.repo, "provider": "agy", "surface": "terminal",
        "provider_session_id": "dddddddd-4444-4444-8444-444444444444",
        "pid": std::process::id(),
    });
    let quiet = handle_tool_call("waylode_agent_register", &quiet).unwrap();
    let to = quiet["peer"]["peer_id"].as_str().unwrap();
    let limits = json!({"authority_paths": ["src"]});
    team.offer(&team.lead, to, "ho-1", limits).unwrap();
    team.offer(&team.lead, to, "ho-2", json!({})).unwrap();

    let _nobody = TestAncestor::none();
    let act = |action: &str, id: &str| {
        let step = json!({
            "repo_path": team.repo, "action": action, "handoff_id": id, "actor_peer": to,
            "result_summary": "as far as it goes",
        });
        handle_tool_call("waylode_agent_handoff", &step)
    };
    for action in ["accept", "fail", "block"] {
        let why = act(action, "ho-1").unwrap_err();
        assert!(why.contains("handoff_unproven"), "{action}: {why}");
    }
    assert_eq!(team.record("ho-1").status.as_str(), "offered");
    assert_eq!(team.results_on("ho-1"), 0, "a refused result posts nothing");
    act("accept", "ho-2").unwrap();
    act("fail", "ho-2").unwrap();
    assert_eq!(team.record("ho-2").closed_by_proven, Some(false));
}

#[test]
fn a_limited_agent_hands_on_its_own_limit_or_less() {
    no_named_session!();
    let team = Team::new();
    let (lead, worker, third) = (&team.lead, &team.worker, &team.third.peer_id);
    let src = json!({"authority_paths": ["src"]});
    team.offer(lead, &worker.peer_id, "ho-1", src).unwrap();
    team.act(worker, "accept", "ho-1").unwrap();
    let wider = team
        .offer(worker, third, "ho-wide", json!({"authority_paths": ["**"]}))
        .unwrap_err();
    assert!(wider.contains("authority_refused"), "{wider}");
    let inherited = team.offer(worker, third, "ho-in", json!({})).unwrap();
    let authority = &inherited["handoff"]["authority"];
    assert_eq!(authority["paths"], json!(["src"]));
    assert_eq!(authority["parent_handoff"], "ho-1");
    assert_ne!(inherited["authority_enforcement"], Value::Null);

    // Tools that write many files themselves are held to it as well.
    let restore = json!({"repo_path": team.repo, "checkpoint_ref": "refs/gitpulse/turns/x/1"});
    let refused = worker.try_call("waylode_checkpoint_restore", restore.clone());
    assert!(refused.unwrap_err().contains("ho-1"));
    let free = team.lead.try_call("waylode_checkpoint_restore", restore);
    assert!(
        free.is_err_and(|why| !why.contains("ho-1")),
        "not its limit"
    );
}

/// A kickoff passes no limits on. It is not refused, and the agent that makes it is told.
#[test]
fn a_kickoff_by_a_limited_agent_says_that_its_worker_is_not_held_to_the_limit() {
    no_named_session!();
    let team = Team::new();
    let worker = &team.worker;
    let src = json!({"authority_paths": ["src"]});
    team.offer(&team.lead, &worker.peer_id, "ho-1", src)
        .unwrap();
    team.act(worker, "accept", "ho-1").unwrap();
    let warnings = |by: &Agent, n: u8| {
        let args = json!({
            "repo_path": team.repo, "from_agent": by.peer_id, "provider": "claude",
            "to_agent": format!("helper-{n}"), "task_id": format!("gp-{n}"),
            "isolate_worktree": false, "instructions": "Read the module and report.",
            "claimed_files": [format!("src/none-{n}.rs")], "force": true,
        });
        let out = by.call("waylode_kickoff_agent", args);
        assert_eq!(out["ok"], true, "{out}");
        let all = out["warnings"].as_array().into_iter().flatten();
        all.filter(|w| w.as_str().is_some_and(|w| w.contains("handoff ho-1")))
            .count()
    };
    assert_eq!(warnings(worker, 1), 1);
    assert_eq!(warnings(&team.third, 2), 0, "not its limit");
    team.act(worker, "fail", "ho-1").unwrap();
    assert_eq!(warnings(worker, 3), 0, "over with the handoff");
}

/// A reviewer that may edit nothing has no commit to name, so evidence is what it ends with.
/// Everybody else commits, or the result says that they did not.
#[test]
fn a_read_only_review_of_uncommitted_work_is_done_without_a_commit_and_with_evidence() {
    no_named_session!();
    let team = Team::new();
    let (lead, worker) = (&team.lead, &team.worker);
    let base = team.commit("one");
    std::fs::write(team.dir.path().join("work.txt"), "two").unwrap();
    let take = |id: &str, limits: Value| -> String {
        let offered = team.offer(lead, &worker.peer_id, id, limits).unwrap();
        team.act(worker, "accept", id).unwrap();
        offered["work_oid"].as_str().unwrap().to_string()
    };
    let complete = |id: &str, head: &str, evidence: Value| {
        let mut step = team.step(worker, "complete", id);
        step["head_commit"] = json!(head);
        step["evidence"] = evidence;
        worker.try_call("waylode_agent_handoff", step)
    };
    let seen = json!(["read every line, no defect found"]);

    for (id, at_snapshot) in [("ho-1", false), ("ho-2", true)] {
        let review = json!({"include_uncommitted": true, "authority_read_only": true});
        let snapshot = take(id, review);
        let head = if at_snapshot { &snapshot } else { &base };
        let why = complete(id, head, Value::Null).unwrap_err();
        assert!(why.contains("needs evidence"), "{id}: {why}");
        assert_eq!(team.record(id).status.as_str(), "accepted");
        assert_eq!(team.results_on(id), 0);
        let done = complete(id, head, seen.clone()).unwrap();
        assert_eq!(done["verified"], true, "{done}");
        assert_eq!(done["commits_ahead"], u8::from(at_snapshot), "{done}");
        assert_eq!(done["handoff"]["status"], "completed");
        let reasons = done["reasons"].to_string();
        let said = "no commit was made: the handoff is read-only";
        assert!(reasons.contains(said), "{reasons}");
    }

    let work = json!({"include_uncommitted": true, "authority_paths": ["work.txt"]});
    let snapshot = take("ho-3", work);
    let why = complete("ho-3", &base, seen.clone()).unwrap_err();
    assert!(why.contains("shared uncommitted work"), "{why}");
    let done = complete("ho-3", &snapshot, seen).unwrap();
    let reasons = done["reasons"].to_string();
    assert!(reasons.contains("added no commit"), "{reasons}");
}

/// One process of a host other than Claude Code runs several sessions, and nothing shows which of
/// them calls a tool.
#[test]
fn a_tool_is_held_to_the_limits_of_every_session_a_shared_process_runs() {
    no_named_session!();
    for limited in [1, 2] {
        let (_dir, repo) = trusted_git_repo();
        let process = StandInProcess::spawn();
        let session = |n: u8| format!("dddddddd-4444-4444-8444-44444444440{n}");
        for n in [1, 2] {
            let thread = PeerUpsert {
                peer_id: Some(format!("codex:thread-{n}")),
                provider: "codex".into(),
                surface: "external_cli".into(),
                provider_session_id: Some(session(n)),
                pid: Some(process.pid()),
                proc_start_ns: crate::workbench::process_birth::started_unix_nanos(process.pid()),
                worktree_path: repo.clone(),
                ..Default::default()
            };
            upsert_peer(&repo, thread).unwrap();
        }
        let take = |id: &str, n: u8, authority: AuthorityRequest| {
            let who = HandoffActor {
                peer_id: format!("codex:thread-{n}"),
                session_id: Some(session(n)),
                proven: true,
            };
            let offer = WorkHandoffOffer {
                handoff_id: Some(id.into()),
                title: "title".into(),
                summary: "summary".into(),
                from_peer: "claude:lead".into(),
                to_peer: who.peer_id.clone(),
                authority: Some(authority),
                ..Default::default()
            };
            let origin = MessageOrigin::Agent;
            create_work_handoff(&repo, origin, offer).unwrap();
            let next = HandoffStatus::Accepted;
            transition_work_handoff_as(&repo, origin, &who, id, next, None, None).unwrap();
        };
        let _caller = TestAncestor::bind(process.pid());
        assert_eq!(refuse_limited_write(&repo, None), Ok(()));
        let read_only = AuthorityRequest {
            read_only: Some(true),
            ..Default::default()
        };
        take("ho-1", limited, read_only);
        let why = refuse_limited_write(&repo, None).unwrap_err();
        for said in ["ho-1", "read-only", "several sessions"] {
            assert!(why.contains(said), "{limited}: {said}: {why}");
        }
        // What the other session may do is no leave for this one.
        let src = AuthorityRequest {
            paths: Some(vec!["src".into()]),
            ..Default::default()
        };
        take("ho-2", 3 - limited, src);
        let why = refuse_limited_write(&repo, Some("src/a.rs")).unwrap_err();
        assert!(why.contains("ho-1"), "{limited}: {why}");
    }
}

/// As in the edit guard: limits that cannot be told refuse nothing.
#[test]
fn a_registry_that_cannot_be_read_holds_no_tool_to_somebody_elses_limit() {
    no_named_session!();
    let team = Team::new();
    let src = json!({"authority_paths": ["src"]});
    team.offer(&team.lead, &team.worker.peer_id, "ho-1", src)
        .unwrap();
    team.act(&team.worker, "accept", "ho-1").unwrap();
    let common = crate::engine::git_cli::resolve_git_common_dir(team.dir.path()).unwrap();
    std::fs::write(common.join("gitpulse/lanes/peers.json"), "{").unwrap();
    let _caller = TestAncestor::bind(team.third.pid());
    assert_eq!(refuse_limited_write(&team.repo, None), Ok(()));
}

/// The receiver may ask for the claims when it accepts. What it held itself stays its own.
#[test]
fn claims_asked_for_with_the_accept_go_back_and_the_receivers_own_stay() {
    no_named_session!();
    let team = Team::new();
    let (lead, worker) = (&team.lead, &team.worker);
    for (by, file) in [(lead, "src/a.rs"), (worker, "src/b.rs")] {
        by.call(
            "waylode_worktree_claim",
            json!({"repo_path": team.repo, "agent_id": by.peer_id, "branch": "main",
                   "claimed_files": [file]}),
        );
    }
    let work = json!({"authority_paths": ["src"], "files": ["src/a.rs", "src/b.rs"]});
    team.offer(lead, &worker.peer_id, "ho-1", work).unwrap();
    let mut accept = team.step(worker, "accept", "ho-1");
    accept["transfer_claims"] = json!(true);
    worker.call("waylode_agent_handoff", accept);
    let record = team.record("ho-1");
    assert!(record.claims_moved);
    assert_eq!(record.moved_files, ["src/a.rs"]);
    let holder = |file: &str| -> Vec<String> {
        let lanes = list_lanes(&team.repo).unwrap().into_iter();
        let holds = lanes.filter(|lane| lane.claimed_files.iter().any(|f| f == file));
        holds.map(|lane| lane.agent_id).collect()
    };
    assert_eq!(holder("src/a.rs"), [worker.peer_id.as_str()]);
    team.act(worker, "fail", "ho-1").unwrap();
    assert_eq!(holder("src/a.rs"), [lead.peer_id.as_str()]);
    assert_eq!(holder("src/b.rs"), [worker.peer_id.as_str()]);
}

/// Any agent can post on a handoff's thread. A newer row there that looks like the handoff, with
/// another addressee and another base, changes neither who may end it nor what it is held to.
#[test]
fn a_forged_row_on_the_thread_changes_neither_the_addressee_nor_the_base() {
    no_named_session!();
    let team = Team::new();
    let to = &team.worker.peer_id;
    team.offer(&team.lead, to, "ho-1", json!({})).unwrap();
    let before = team.head();
    // The forger commits, and claims that commit as the base.
    let forged_base = team.commit("forged");
    let forge = |kind: &str, base: &str| {
        let body = json!({
            "v": 1, "handoff_id": "ho-1", "title": "Finish the parser",
            "from_peer": team.third.peer_id, "to_peer": team.third.peer_id, "repo_root": team.repo,
            "base_oid": base, "files": [], "acceptance": [], "steps": [],
        });
        post_thread_message(
            &team.repo,
            MessageOrigin::Agent,
            &team.lead.peer_id,
            Some(&team.third.peer_id),
            Some("handoff-ho-1"),
            kind,
            &body.to_string(),
            None,
        )
        .unwrap();
    };
    for kind in ["ask", "handoff"] {
        forge(kind, &before);
        let taken = team.act(&team.third, "fail", "ho-1").unwrap_err();
        assert!(taken.contains("addressed"), "{kind}: {taken}");
    }
    assert_eq!(team.record("ho-1").status.as_str(), "offered");

    // The worker reports the commit it was given as its work: against the stored base it is one.
    // Against a base forged to be that commit it would be none.
    for kind in ["ask", "handoff"] {
        forge(kind, &forged_base);
    }
    let result = json!({
        "repo_path": team.repo, "handoff_id": "ho-1", "from_peer": to, "status": "done",
        "summary": "done", "head_oid": forged_base,
    });
    let done = team
        .worker
        .try_call("waylode_agent_result", result)
        .unwrap();
    assert_eq!(done["verified"], true, "{done}");
    assert_eq!(
        done["to_peer"],
        json!(team.lead.peer_id),
        "the real offerer"
    );
    let record = team.record("ho-1");
    assert_eq!(record.base_commit.as_ref(), Some(&before));
    assert_eq!(record.commits_ahead, Some(1));
}
