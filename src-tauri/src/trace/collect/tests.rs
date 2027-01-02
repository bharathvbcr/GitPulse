// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::campaigns::dag::{save_supervisor, CampaignDag};
use crate::ledger::{ActorKind, Draft, EventStamp};
use crate::trace::digest::TraceKey;
use serde_json::json;

/// 2026-09-21, in epoch milliseconds.
pub(crate) const START: u64 = 1_790_000_000_000;

pub(crate) struct Repo {
    _dir: tempfile::TempDir,
    pub(crate) path: String,
}

impl Repo {
    pub(crate) fn new() -> Self {
        let dir = crate::test_support::git_repo();
        let path = crate::engine::git_cli::validate_repo(&dir.path().to_string_lossy())
            .expect("a trusted repository")
            .to_string_lossy()
            .into_owned();
        Self { _dir: dir, path }
    }

    /// Writes a row dated `second` and returns its ulid.
    pub(crate) fn row(
        &self,
        second: u64,
        session: Option<&str>,
        action: &str,
        object: &str,
        failed: bool,
        detail: Value,
    ) -> String {
        self.draft(Draft {
            repo_path: self.path.clone(),
            actor_kind: Some(ActorKind::Agent),
            session_id: session.map(str::to_string),
            action: action.into(),
            object: Some(object.into()),
            outcome: Some(if failed {
                ledger::Outcome::Failed
            } else {
                ledger::Outcome::Ok
            }),
            detail_json: Some(detail.to_string()),
            event_stamp: Some(EventStamp {
                occurred_at: ledger::ids::iso8601_utc(START + second * 1000),
                occurred_at_basis: "transcript".into(),
                task_basis: "unbound".into(),
            }),
            ..Draft::default()
        })
    }

    pub(crate) fn draft(&self, draft: Draft) -> String {
        let id = ledger::append(draft).expect("append");
        let query = EventQuery {
            after: id - 1,
            limit: 1,
            ..EventQuery::default()
        };
        ledger::query_readonly_page(&self.path, &query, ledger::PAGE_MAX_BYTES)
            .expect("read")
            .expect("a ledger")
            .events
            .remove(0)
            .ulid
    }

    /// A shell command whose result was read.
    pub(crate) fn command(&self, second: u64, session: &str, command: &str, ok: bool) -> String {
        let call = format!("call-{session}-{second}");
        let result = if ok { "ok" } else { "error" };
        let detail = json!({ "tool": "Bash", "result": result, "tool_use_id": call });
        self.row(second, Some(session), COMMAND, command, !ok, detail)
    }

    /// The error of the command that [`Self::command`] wrote for `second`.
    pub(crate) fn error(&self, second: u64, session: &str, class: &str) -> String {
        let call = format!("call-{session}-{second}");
        let detail = json!({ "tool": "Bash", "error_class": class });
        self.row(second + 1, Some(session), TOOL_ERROR, &call, true, detail)
    }

    pub(crate) fn sees(&self, second: u64, session: &str, kinds: &[(InputKind, &str)]) -> String {
        let key = TraceKey::fixed(1);
        let mut inputs = InputSet::default();
        for (kind, value) in kinds {
            inputs.digest(&key, *kind, &[value.as_bytes()]);
            inputs.plain(*kind, value);
        }
        let detail = json!({ "inputs": inputs.to_json() });
        let object = format!("line-{second}");
        self.row(second, Some(session), CONTEXT, &object, false, detail)
    }

    fn read(&self, selectors: Selectors) -> (Trace, Vec<Trial>, bool) {
        match collect(&self.path, Target::of(selectors).expect("a target")).expect("a read") {
            Collected::Failure { trace, trials, cut } => (trace, trials, cut),
            Collected::Nothing { note, .. } => panic!("nothing: {note}"),
        }
    }
}

fn of_event(ulid: &str) -> Selectors {
    Selectors {
        event_ulid: Some(ulid.into()),
        ..Selectors::default()
    }
}

fn find<'a>(trace: &'a Trace, link: &str) -> Option<&'a Step> {
    let link = Link::parse(link).expect("a link");
    trace.steps.iter().find(|step| step.is(&link))
}

#[test]
fn one_selector_at_most_and_a_step_needs_its_campaign() {
    let some = || Some("x".to_string());
    assert_eq!(Target::of(Selectors::default()), Ok(Target::Newest));
    assert!(Target::of(Selectors {
        node_id: some(),
        ..Selectors::default()
    })
    .is_err());
    assert!(Target::of(Selectors {
        event_ulid: some(),
        session_id: some(),
        ..Selectors::default()
    })
    .is_err());
    assert_eq!(
        Target::parse("campaign:c/n"),
        Ok(Target::Campaign("c".into(), Some("n".into())))
    );
    assert_eq!(Target::parse("01ABC"), Ok(Target::Event("01ABC".into())));
    assert!(Target::parse("session:s").is_err());
    assert!(Target::parse("no such").is_err());
}

#[test]
fn inputs_hold_until_another_row_shows_otherwise_and_each_subagent_has_its_own() {
    let repo = Repo::new();
    repo.sees(
        1,
        "A",
        &[(InputKind::Memory, "old"), (InputKind::Model, "m")],
    );
    let before = repo.command(2, "A", "one", true);
    repo.sees(3, "A", &[(InputKind::Memory, "new")]);
    let helper = repo.row(
        4,
        Some("A"),
        COMMAND,
        "two",
        false,
        json!({ "tool": "Bash", "result": "ok", "subagent_id": "h" }),
    );
    let failed = repo.command(5, "A", "three", false);
    repo.command(6, "A", "after the failure", true);
    let (trace, _, cut) = repo.read(of_event(&failed));
    assert!(!cut, "{:?}", trace.gaps);
    let inputs = |ulid: &str| {
        find(&trace, &format!("event:{ulid}"))
            .expect("a step")
            .inputs
            .clone()
    };
    assert_eq!(
        inputs(&before).same(&inputs(&failed), InputKind::Memory),
        Some(false)
    );
    assert_eq!(
        inputs(&before).same(&inputs(&failed), InputKind::Model),
        Some(true)
    );
    assert!(inputs(&helper).is_empty());
    assert!(!trace.steps.iter().any(|s| s.label.contains("after")));
}

#[test]
fn an_error_row_joins_its_call_and_either_one_names_the_failure() {
    let repo = Repo::new();
    let call = repo.command(1, "A", "make", false);
    let error = repo.error(1, "A", "timeout");
    let alone = repo.row(
        9,
        Some("A"),
        TOOL_ERROR,
        "call-of-a-tool-without-rows",
        true,
        json!({ "tool": "WebFetch", "error_class": "rate_limited" }),
    );
    for ulid in [&call, &error] {
        let (trace, _, _) = repo.read(of_event(ulid));
        assert_eq!(trace.failure.to_string(), format!("event:{call}"));
        assert_eq!(trace.steps.len(), 1);
        assert_eq!(trace.steps[0].error_class, Some(ErrorClass::Timeout));
    }
    let (trace, _, _) = repo.read(Selectors::default());
    assert_eq!(trace.failure.to_string(), format!("event:{alone}"));
    assert_eq!(
        find(&trace, &format!("event:{alone}")).and_then(|s| s.error_class),
        Some(ErrorClass::RateLimited)
    );
}

#[test]
fn a_call_without_a_result_and_a_row_with_a_broken_detail_are_unknown_and_the_latter_a_gap() {
    let repo = Repo::new();
    let unread = repo.row(1, Some("A"), COMMAND, "a", false, json!({ "tool": "Bash" }));
    let broken = repo.draft(Draft {
        repo_path: repo.path.clone(),
        session_id: Some("A".into()),
        action: COMMAND.into(),
        object: Some("b".into()),
        detail_json: Some("{\"result\": \"ok\"".into()),
        ..Draft::default()
    });
    // The broken row has no date of its own, so it is dated when it was written.
    let failed = repo.draft(Draft {
        repo_path: repo.path.clone(),
        session_id: Some("A".into()),
        action: COMMAND.into(),
        object: Some("c".into()),
        outcome: Some(ledger::Outcome::Failed),
        ..Draft::default()
    });
    let (trace, _, _) = repo.read(of_event(&failed));
    assert_eq!(
        find(&trace, &format!("event:{broken}")).map(|s| s.outcome),
        Some(Outcome::Unknown)
    );
    assert!(trace
        .gaps
        .contains(&format!("the detail of event:{broken} can't be read")));
    // Dated by the transcript, long after the other two.
    let (trace, _, _) = repo.read(of_event(&unread));
    assert_eq!(
        find(&trace, &format!("event:{unread}")).map(|s| s.outcome),
        Some(Outcome::Unknown)
    );
}

#[test]
fn a_response_names_the_model_only_for_an_agent_whose_rows_never_show_it() {
    let repo = Repo::new();
    let usage = |second, session, model| {
        let detail = json!({ "model": model });
        repo.row(second, Some(session), USAGE, "m", false, detail)
    };
    for session in ["A", "B"] {
        usage(1, session, "one");
        usage(2, session, "<synthetic>");
        usage(3, session, "two");
    }
    repo.sees(4, "B", &[(InputKind::Model, "asked")]);
    for (session, expected, steps) in [("A", "two", 2), ("B", "asked", 2)] {
        let failed = repo.command(5, session, "x", false);
        let (trace, _, _) = repo.read(of_event(&failed));
        let step = find(&trace, &format!("event:{failed}")).expect("a step");
        assert_eq!(step.inputs.get(InputKind::Model), Some(expected));
        assert_eq!(trace.steps.len(), steps, "{session}");
    }
}

#[test]
fn a_handoff_leads_to_the_offerers_session_and_its_result_back_to_the_receivers() {
    let repo = Repo::new();
    let between = |second, status: &str, from: &str, to: &str| {
        let detail = json!({
            "handoff_id": "ho-1", "status": status, "from_session": from, "to_session": to
        });
        repo.row(second, Some(from), HANDOFF, "ho-1", false, detail)
    };
    repo.command(1, "B", "in B", true);
    between(2, "offered", "B", "A");
    between(3, "accepted", "A", "B");
    let in_a = repo.command(4, "A", "in A", false);
    between(5, "completed", "A", "B");
    let in_b = repo.command(6, "B", "b after the result", false);

    let (trace, _, _) = repo.read(of_event(&in_a));
    let handoff = find(&trace, "handoff:ho-1").expect("the handoff");
    assert_eq!(handoff.standing, None, "its result came after the failure");
    assert!(trace.steps.iter().any(|s| s.label.ends_with("in B")));

    let (trace, _, _) = repo.read(of_event(&in_b));
    let handoff = find(&trace, "handoff:ho-1").expect("the handoff");
    assert_eq!(handoff.standing, Some(Standing::Unverified));
    assert!(trace.steps.iter().any(|s| s.label.ends_with("in A")));

    let (trace, _, _) = repo.read(Selectors {
        handoff_id: Some("ho-1".into()),
        ..Selectors::default()
    });
    assert_eq!(trace.failure.to_string(), format!("event:{in_a}"));
}

#[test]
fn a_terminals_session_and_its_agents_are_one() {
    let repo = Repo::new();
    crate::engine::agent_bus::upsert_peer(
        &repo.path,
        crate::engine::agent_bus::PeerUpsert {
            peer_id: Some("claude-a".into()),
            provider: "claude".into(),
            surface: "terminal".into(),
            provider_session_id: Some("own-id".into()),
            terminal_session_id: Some("term-1".into()),
            worktree_path: repo.path.clone(),
            ..Default::default()
        },
    )
    .expect("a peer");
    repo.row(
        1,
        None,
        HANDOFF,
        "ho-1",
        false,
        json!({ "handoff_id": "ho-1", "status": "offered", "from_session": "x", "to_session": "term-1" }),
    );
    let failed = repo.command(2, "own-id", "make", false);
    let (trace, _, _) = repo.read(Selectors {
        session_id: Some("term-1".into()),
        ..Selectors::default()
    });
    assert_eq!(trace.failure.to_string(), format!("event:{failed}"));
    assert!(find(&trace, "handoff:ho-1").is_some());
}

#[test]
fn links_that_form_a_cycle_end_and_many_sessions_are_cut_and_said_to_be() {
    let repo = Repo::new();
    for n in 0..MAX_SESSIONS + 3 {
        let (from, to) = (format!("s{}", n + 1), format!("s{n}"));
        let detail = json!({
            "msg_id": format!("m{n}"), "from_session": from, "to_session": to,
            "caused_by": [format!("msg:m{}", (n + 1) % 4)],
        });
        repo.row(1, None, MESSAGE, &format!("m{n}"), false, detail);
    }
    let failed = repo.command(2, "s0", "make", false);
    let (trace, _, cut) = repo.read(of_event(&failed));
    assert!(cut);
    assert!(trace
        .gaps
        .iter()
        .any(|gap| gap.starts_with("more than 8 sessions")));
    assert!(analyze::analyze(&trace, &[]).failure.is_some());
}

#[test]
fn another_sessions_edits_since_the_last_pass_are_found() {
    let repo = Repo::new();
    let edit = |second: u64, session: String, worktree: Option<&str>| {
        repo.draft(Draft {
            repo_path: repo.path.clone(),
            worktree_path: worktree.map(str::to_string),
            session_id: Some(session),
            action: EDIT.into(),
            object: Some("lib.rs".into()),
            detail_json: Some(json!({ "tool": "Edit", "result": "ok" }).to_string()),
            event_stamp: Some(EventStamp {
                occurred_at: ledger::ids::iso8601_utc(START + second * 1000),
                occurred_at_basis: "transcript".into(),
                task_basis: "unbound".into(),
            }),
            ..Draft::default()
        })
    };
    let early = edit(1, "B".to_string(), None);
    repo.command(2, "A", "make", true);
    let inside = edit(3, "B".to_string(), None);
    let elsewhere = edit(4, "C".to_string(), Some("/elsewhere"));
    let failed = repo.command(5, "A", "make", false);
    let (trace, _, _) = repo.read(of_event(&failed));
    assert!(find(&trace, &format!("event:{inside}")).is_some_and(|s| s.changes_code));
    for other in [early, elsewhere] {
        assert!(find(&trace, &format!("event:{other}")).is_none());
    }
}

#[test]
fn a_read_that_runs_out_of_pages_is_a_gap() {
    let repo = Repo::new();
    repo.command(1, "A", "make", true);
    let mut reader = Reader::open(&repo.path).expect("a reader");
    reader.pages = PAGES_IN_ALL;
    let rows = reader
        .rows(&action_query(COMMAND), 10, "commands", |_| true)
        .expect("a read");
    assert!(rows.is_empty() && reader.cut);
    assert!(reader.gaps.contains("older rows were not read: commands"));
}

#[test]
fn a_campaign_step_is_read_with_the_steps_it_depends_on() {
    let repo = Repo::new();
    let node = |id: &str, after: &[&str], role| {
        let after = after.iter().map(ToString::to_string).collect();
        CampaignNode::new(id, id, after, "claude", role)
    };
    let mut supervisor = CampaignDagSupervisor::new(CampaignDag {
        id: "camp-1".into(),
        title: "t".into(),
        repo_path: repo.path.clone(),
        base_oid: "a".repeat(40),
        max_concurrency: 1,
        nodes: vec![
            node("impl", &[], NodeRole::Author),
            node("verify", &["impl"], NodeRole::Verifier),
        ],
        created_at_ms: 1,
        updated_at_ms: 1,
    })
    .expect("a campaign");
    let commit = "b".repeat(40);
    supervisor.dag.nodes[0].status = NodeStatus::Passed;
    supervisor.dag.nodes[0].finished_at_ms = Some(5);
    supervisor.run.commits.insert("impl".into(), commit.clone());
    supervisor.dag.nodes[1].status = NodeStatus::Failed;
    supervisor.dag.nodes[1].finished_at_ms = Some(9);
    supervisor.dag.nodes[1].error = Some("the tests\nfail".into());
    save_supervisor(&supervisor).expect("save");

    // A campaign needs no ledger.
    assert!(!ledger::is_initialised(&repo.path));
    let (trace, _, _) = repo.read(Selectors {
        campaign_id: Some("camp-1".into()),
        ..Selectors::default()
    });
    assert_eq!(trace.failure.to_string(), "campaign:camp-1/verify");
    let verify = find(&trace, "campaign:camp-1/verify").expect("the step");
    assert!(verify.label.ends_with("the tests fail"), "{}", verify.label);
    assert_eq!(verify.inputs.get(InputKind::CodeState), Some(&*commit));
    assert!(find(&trace, "campaign:camp-1/impl").is_some_and(|s| s.outcome == Outcome::Ok));
    assert!(!ledger::is_initialised(&repo.path));

    let missing = Target::Campaign("camp-1".into(), Some("nope".into()));
    assert!(collect(&repo.path, missing).is_err());
}

#[test]
fn a_long_label_is_cut_and_keeps_its_length_apart() {
    let (a, b) = ("x".repeat(500), "x".repeat(501));
    assert!(one_line(&a).len() <= MAX_LABEL_BYTES);
    assert_ne!(one_line(&a), one_line(&b));
    assert_eq!(one_line("a\nb"), "a b");
    assert!(one_line(&"\u{e9}".repeat(300)).len() <= MAX_LABEL_BYTES);
}
