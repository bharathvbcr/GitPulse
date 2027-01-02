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

    /// One row for each input, as a transcript shows them. Returns the last one's ulid.
    pub(crate) fn sees(&self, second: u64, session: &str, kinds: &[(InputKind, &str)]) -> String {
        let key = TraceKey::fixed(1);
        let mut last = String::new();
        for (kind, value) in kinds {
            let mut inputs = InputSet::default();
            inputs.digest(&key, *kind, &[value.as_bytes()]);
            inputs.plain(*kind, value);
            let by = match kind {
                InputKind::Memory => ShownBy::Instructions,
                InputKind::ToolSchema => ShownBy::LoadedTools,
                InputKind::SystemPrompt => ShownBy::PromptSnapshot,
                InputKind::Model => ShownBy::Model,
                _ => ShownBy::Prompt,
            };
            let detail = json!({ "inputs": inputs.to_json(), "shown_by": by.as_str() });
            let object = format!("line-{second}-{}", kind.as_str());
            last = self.row(second, Some(session), CONTEXT, &object, false, detail);
        }
        last
    }

    fn read(&self, selectors: Selectors) -> (Trace, Vec<Trial>, bool) {
        match collect(&self.path, Target::of(selectors).expect("a target")).expect("a read") {
            Collected::Failure {
                trace, trials, cut, ..
            } => (trace, trials, cut),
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
    assert_eq!(
        Target::parse("handoff:h"),
        Ok(Target::HandoffStep("h".into()))
    );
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
fn a_response_names_the_model_that_is_shown_only_when_no_other_row_shows_it() {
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
    for (session, expected, steps) in [("A", "two", 2), ("B", "asked", 3)] {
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
    // Each row names the offerer and the receiver, whoever moved it.
    let between = |second, status: &str, by: &str| {
        let detail = json!({ "status": status, "from_session": "B", "to_session": "A" });
        repo.row(second, Some(by), HANDOFF, "ho-1", false, detail)
    };
    repo.command(1, "B", "in B", true);
    between(2, "offered", "B");
    between(3, "accepted", "A");
    let in_a = repo.command(4, "A", "in A", false);
    between(5, "completed", "A");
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
        .any(|gap| gap.starts_with(&format!("more than {MAX_SESSIONS} sessions"))));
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
fn a_handoff_is_its_accepters_and_a_declined_one_went_back() {
    let repo = Repo::new();
    let moved = |second, id: &str, status: &str, to: Option<&str>| {
        let detail = json!({ "status": status, "from_session": "B", "to_session": to });
        repo.row(second, Some("B"), HANDOFF, id, false, detail);
    };
    // Sent to a role nobody is known to hold, and accepted by a session that is known.
    moved(1, "role", "offered", None);
    moved(2, "role", "accepted", Some("A"));
    // Sent to one session, and accepted by the one that came after it.
    moved(1, "after-clear", "offered", Some("old"));
    moved(2, "after-clear", "accepted", Some("A"));
    moved(1, "no", "offered", Some("A"));
    moved(2, "no", "declined", Some("A"));
    let in_a = repo.command(4, "A", "in A", false);
    let in_b = repo.command(4, "B", "in B", false);
    let (trace, _, _) = repo.read(of_event(&in_a));
    for id in ["handoff:role", "handoff:after-clear"] {
        assert!(find(&trace, id).is_some(), "{id}");
    }
    assert!(find(&trace, "handoff:no").is_none());
    let (trace, _, _) = repo.read(of_event(&in_b));
    let declined = find(&trace, "handoff:no").expect("the declined one");
    assert_eq!(declined.outcome, Outcome::Failed);
    assert_eq!(declined.label, "handoff no: declined");
}

#[test]
fn a_statement_of_which_only_the_review_is_left_dates_from_its_handoff() {
    let repo = Repo::new();
    let handoff = json!({ "status": "offered", "from_session": "B", "to_session": "A" });
    repo.row(1, Some("B"), HANDOFF, "ho", false, handoff);
    let failed = repo.command(2, "A", "make", false);
    let review = json!({
        "event": "reviewed", "status": "refuted", "handoff_id": "ho", "side": "offer",
        "from_session": "B", "to_session": "A", "caused_by": ["handoff:ho"],
    });
    repo.row(9, Some("C"), STATEMENT, "ho.o1", false, review);
    let (trace, _, _) = repo.read(of_event(&failed));
    let statement = find(&trace, "statement:ho.o1").expect("the statement");
    assert_eq!(statement.at_ms, START + 1000);
    assert_eq!(statement.standing, Some(Standing::Refuted));
}

#[test]
fn a_kickoffs_thread_is_no_lost_handoff_and_a_sender_without_a_session_is_a_gap() {
    let repo = Repo::new();
    let message = |id: &str, from: Option<&str>, to: Option<&str>, links: &[&str]| {
        let detail = json!({
            "kind": "note", "from_session": from, "to_session": to,
            "handoff_id": "kicked-off", "caused_by": links,
        });
        repo.row(1, from, MESSAGE, id, false, detail);
    };
    message("m1", None, Some("A"), &[]);
    message("m2", Some("B"), None, &[]);
    let failed = repo.command(2, "A", "make", false);
    let gaps = || analyze::analyze(&repo.read(of_event(&failed)).0, &[]).gaps;
    let said = gaps().join("; ");
    assert!(!said.contains("kicked-off"), "{said}");
    assert!(
        said.contains("1 messages, handoffs or statements behind"),
        "{said}"
    );
    assert!(
        said.contains("1 messages or handoffs before this failure"),
        "{said}"
    );
    // One that its sender is recorded to have worked under did exist.
    message("m3", Some("B"), Some("A"), &["handoff:kicked-off"]);
    assert!(gaps()
        .join("; ")
        .contains("handoff:kicked-off is named as a cause"));
}

#[test]
fn an_input_whose_row_does_not_say_what_showed_it_is_compared_with_nothing() {
    let repo = Repo::new();
    let shown = |second: u64, value: &str| {
        let mut inputs = InputSet::default();
        inputs.digest(&TraceKey::fixed(1), InputKind::Memory, &[value.as_bytes()]);
        let detail = json!({ "inputs": inputs.to_json() });
        repo.row(second, Some("A"), CONTEXT, value, false, detail);
    };
    shown(1, "one");
    repo.command(2, "A", "a", true);
    shown(3, "two");
    let failed = repo.command(4, "A", "b", false);
    let analysis = analyze::analyze(&repo.read(of_event(&failed)).0, &[]);
    assert!(analysis.suspects.is_empty());
    let said = analysis.gaps.join("; ");
    assert!(said.contains("recorded in different ways"), "{said}");
}

/// A record an agent could have written says what its steps did, and is not believed.
#[test]
fn the_evidence_of_an_imported_campaign_is_not_used() {
    let repo = Repo::new();
    let mut supervisor = two_steps(&repo);
    supervisor.dag.nodes[1].status = NodeStatus::Failed;
    supervisor.dag.nodes[1].error = Some("it is the model".into());
    let mut inputs = InputSet::default();
    inputs.plain(InputKind::Model, "forged");
    let evidence = NodeEvidence {
        inputs: inputs.to_json(),
        session_id: Some("forged-session".into()),
        failure_stage: Some(FailureStage::Timeout),
        ..NodeEvidence::default()
    };
    supervisor.run.evidence.insert("verify".into(), evidence);
    let dir = crate::campaigns::dag::old_campaign_dir(std::path::Path::new(&repo.path))
        .expect("a folder");
    std::fs::create_dir_all(&dir).expect("mkdir");
    let text = serde_json::to_string(&supervisor).expect("json");
    std::fs::write(dir.join("camp-1.json"), text).expect("write");
    let (trace, _, _) = repo.read(Selectors {
        campaign_id: Some("camp-1".into()),
        ..Selectors::default()
    });
    let verify = find(&trace, "campaign:camp-1/verify").expect("the step");
    assert!(verify.inputs.is_empty() && verify.session.is_none());
    assert_eq!(verify.error_class, None);
    assert!(
        verify.label.ends_with("it is the model"),
        "{}",
        verify.label
    );
    assert!(trace.gaps.iter().any(|gap| gap.contains("is not used")));
}

fn two_steps(repo: &Repo) -> CampaignDagSupervisor {
    let node = |id: &str, after: &[&str], role| {
        let after = after.iter().map(ToString::to_string).collect();
        CampaignNode::new(id, id, after, "claude", role)
    };
    CampaignDagSupervisor::new(CampaignDag {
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
    .expect("a campaign")
}

#[test]
fn a_campaign_step_is_read_with_the_steps_it_depends_on() {
    let repo = Repo::new();
    let mut supervisor = two_steps(&repo);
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

fn responds(repo: &Repo, second: u64, model: &str) -> String {
    let detail = json!({ "model": model });
    repo.row(second, Some("A"), USAGE, "m", false, detail)
}

/// The suspects of the failure that is `ulid`: category, step and confidence.
fn suspected(repo: &Repo, ulid: &str) -> Vec<(&'static str, String, &'static str)> {
    let (trace, trials, _) = repo.read(of_event(ulid));
    analyze::analyze(&trace, &trials)
        .suspects
        .iter()
        .map(|s| {
            (
                s.category.as_str(),
                s.step.id.to_string(),
                s.confidence.as_str(),
            )
        })
        .collect()
}

#[test]
fn a_model_the_host_switched_to_by_itself_is_a_suspect() {
    let repo = Repo::new();
    repo.sees(1, "A", &[(InputKind::Model, "asked")]);
    responds(&repo, 2, "one");
    repo.command(3, "A", "a", true);
    let same = repo.command(4, "A", "b", false);
    // A name that is only spelled otherwise than the one asked for is no change.
    assert!(suspected(&repo, &same).is_empty());
    repo.command(5, "A", "b", true);
    let switch = responds(&repo, 6, "two");
    let failed = repo.command(7, "A", "c", false);
    assert_eq!(
        suspected(&repo, &failed),
        [("model", format!("event:{switch}"), "high")]
    );
}

/// A response is counted when it is over, so its row is written after the calls it made.
#[test]
fn a_call_ran_on_the_model_of_the_response_that_made_it() {
    let repo = Repo::new();
    responds(&repo, 1, "one");
    repo.command(2, "A", "a", true);
    let failed = repo.command(3, "A", "b", false);
    responds(&repo, 3, "two");
    assert_eq!(
        suspected(&repo, &failed),
        [("model", format!("event:{failed}"), "high")]
    );
}

#[test]
fn an_input_that_could_not_be_read_again_is_missing_and_not_the_same() {
    let repo = Repo::new();
    repo.sees(1, "A", &[(InputKind::Prompt, "old")]);
    repo.command(2, "A", "a", true);
    let detail = json!({
        "inputs": InputSet::default().to_json(), "shown_by": "prompt",
        "unread": ["prompt", "of a later version"],
    });
    repo.row(3, Some("A"), CONTEXT, "line-3", false, detail);
    let failed = repo.command(4, "A", "b", false);
    let (trace, _, _) = repo.read(of_event(&failed));
    let gaps = analyze::analyze(&trace, &[]).gaps;
    let said = "input prompt was not observed at the failed step".to_string();
    assert!(gaps.contains(&said), "{gaps:?}");
}

/// Only some tools have a row for each call, so nothing shows whether one passed in between.
#[test]
fn two_failed_calls_of_a_tool_without_rows_are_not_one_failure() {
    for tool in [Some("Read"), None] {
        let repo = Repo::new();
        let error = |second: u64| {
            let mut detail = json!({ "error_class": "not_found" });
            if let Some(tool) = tool {
                detail["tool"] = tool.into();
            }
            let call = format!("toolu-{second}");
            repo.row(second, Some("A"), TOOL_ERROR, &call, true, detail)
        };
        repo.sees(1, "A", &[(InputKind::Memory, "old")]);
        repo.command(2, "A", "a", true);
        error(3);
        repo.command(4, "A", "b", true);
        let change = repo.sees(40, "A", &[(InputKind::Memory, "new")]);
        repo.command(49, "A", "c", true);
        let failed = error(50);
        let found = suspected(&repo, &failed);
        let memory = ("memory", format!("event:{change}"), "medium");
        assert!(found.contains(&memory), "{tool:?}: {found:?}");
        let (trace, _, _) = repo.read(of_event(&failed));
        let analysis = analyze::analyze(&trace, &[]);
        let mut evidence = analysis.suspects.iter().flat_map(|s| &s.evidence);
        assert!(!evidence.any(|e| e.contains("times in a row")));
        let divergence = analysis.first_divergence.expect("the change of memory").0;
        assert_eq!(divergence.id.to_string(), format!("event:{change}"));
    }
}

#[test]
fn a_call_without_a_tools_name_is_labelled_by_what_it_did() {
    let repo = Repo::new();
    let detail = json!({ "result": "error" });
    let command = repo.row(1, Some("A"), COMMAND, "cargo test", true, detail);
    let error = repo.row(2, Some("A"), TOOL_ERROR, "t1", true, json!({}));
    let (trace, _, _) = repo.read(of_event(&error));
    for (ulid, label) in [(command, "cargo test"), (error, "call failed")] {
        let step = find(&trace, &format!("event:{ulid}")).expect("a step");
        assert_eq!(step.label, label);
    }
}

#[test]
fn an_edit_that_failed_changed_no_file_and_one_without_a_result_may_have() {
    let repo = Repo::new();
    repo.command(1, "A", "make", true);
    let refused = json!({ "tool": "Edit", "result": "error" });
    repo.row(2, Some("B"), EDIT, "lib.rs", true, refused);
    // A subagent of the failing session, whose error came in a row of its own.
    let call = json!({ "tool": "Edit", "tool_use_id": "t3", "subagent_id": "h" });
    repo.row(3, Some("A"), EDIT, "lib.rs", false, call);
    let error = json!({ "tool": "Edit", "error_class": "not_found", "subagent_id": "h" });
    repo.row(3, Some("A"), TOOL_ERROR, "t3", true, error);
    let failed = repo.command(5, "A", "make", false);
    assert!(suspected(&repo, &failed).is_empty());

    let unknown = json!({ "tool": "Edit" });
    let edit = repo.row(4, Some("B"), EDIT, "lib.rs", false, unknown);
    assert_eq!(
        suspected(&repo, &failed),
        [("code", format!("event:{edit}"), "low")]
    );
}

#[test]
fn an_edit_is_collected_from_when_the_failed_command_last_passed() {
    let repo = Repo::new();
    repo.command(1, "A", "make", true);
    let edit = json!({ "tool": "Edit", "result": "ok" });
    let edit = repo.row(2, Some("B"), EDIT, "lib.rs", false, edit);
    repo.command(3, "A", "ls", true);
    let failed = repo.command(4, "A", "make", false);
    assert_eq!(
        suspected(&repo, &failed),
        [("code", format!("event:{edit}"), "low")]
    );
}

#[test]
fn the_walk_leaves_pages_for_the_edits_and_the_replays() {
    let repo = Repo::new();
    repo.command(1, "A", "make", true);
    let edit = json!({ "tool": "Edit", "result": "ok" });
    let edit = repo.row(2, Some("B"), EDIT, "lib.rs", false, edit);
    let failed = repo.command(3, "A", "make", false);
    let mut reader = Reader::open(&repo.path).expect("a reader");
    let found = reader.find(Target::Event(failed)).expect("a read");
    let failure = found.expect("a failure");
    // Enough for the steps of the session itself and no more.
    reader.pages = PAGES_IN_ALL - reader.reserved - SESSION_ACTIONS.len() - 1;
    let trace = reader.trace(failure).expect("a trace");
    assert!(find(&trace, &format!("event:{edit}")).is_some());
    let (trials, all) = reader.trials(&trace).expect("a read");
    assert!(trials.is_empty() && all);
}

#[test]
fn the_nearest_is_visited_first_and_then_links_and_the_session_needed_longest() {
    let session = |name: &str, at| (Visit::Session(name.into(), at), 1);
    let link = |kind, id, hop| (Visit::Link(Link::new(kind, id).expect("a link")), hop);
    let mut queue = VecDeque::from([
        link(LinkKind::Message, "far", 2),
        session("early", 1),
        session("late", 9),
        link(LinkKind::Message, "near", 1),
        link(LinkKind::Handoff, "near", 1),
        session("middle", 5),
    ]);
    let mut order = Vec::new();
    while let Some((visit, _)) = next_visit(&mut queue) {
        order.push(match visit {
            Visit::Session(name, _) => name,
            Visit::Link(link) => link.to_string(),
        });
    }
    let expected = [
        "handoff:near",
        "msg:near",
        "late",
        "middle",
        "early",
        "msg:far",
    ];
    assert_eq!(order, expected);
}

/// The usage of a Codex response repeats the model of its turn, and comes after the calls.
#[test]
fn a_codex_model_changes_once_where_its_turn_says_so() {
    let repo = Repo::new();
    let turn = |second, model: &str| {
        let mut inputs = InputSet::default();
        inputs.plain(InputKind::Model, model);
        let detail = json!({ "inputs": inputs.to_json(), "shown_by": "turn_context" });
        repo.row(second, Some("A"), CONTEXT, "turn", false, detail)
    };
    let used = |second, model: &str| {
        let detail = json!({ "model": model });
        repo.row(second, Some("A"), USAGE, "response", false, detail)
    };
    turn(1, "one");
    repo.command(2, "A", "make a", true);
    used(3, "one");
    let switch = turn(4, "two");
    repo.command(5, "A", "make b", true);
    used(6, "two");
    repo.command(7, "A", "make c", false);
    let (trace, _, _) = repo.read(Selectors::default());
    assert!(
        trace
            .steps
            .iter()
            .all(|step| !step.label.starts_with("model in use")),
        "{:#?}",
        trace.steps
    );
    let models: Vec<_> = analyze::analyze(&trace, &[])
        .suspects
        .into_iter()
        .filter(|suspect| suspect.category == analyze::Category::Model)
        .map(|suspect| (suspect.step.id.to_string(), suspect.confidence))
        .collect();
    assert_eq!(
        models,
        [(format!("event:{switch}"), analyze::Confidence::Medium)]
    );
}

/// Seventeen agents that only chat with the one that failed, and the one that gave it the work.
#[test]
fn who_handed_over_the_work_is_read_before_who_only_wrote() {
    let repo = Repo::new();
    let refuted = json!({
        "statement_id": "st-1", "status": "refuted", "from_session": "X", "to_session": "O"
    });
    repo.row(1, Some("X"), "agent.statement", "st-1", false, refuted);
    let handoff = json!({
        "handoff_id": "ho-1", "status": "accepted", "from_session": "O", "to_session": "A"
    });
    repo.row(2, Some("O"), "agent.handoff", "ho-1", false, handoff);
    for n in 0..17 {
        let peer = format!("P{n}");
        let message = json!({ "from_session": peer, "to_session": "A" });
        let id = format!("msg-{n}");
        repo.row(10 + n, Some(&peer), "agent.message", &id, false, message);
    }
    repo.command(60, "A", "cargo test", false);
    repo.error(60, "A", "command_failed");
    let (trace, _, cut) = repo.read(Selectors::default());
    assert!(cut, "there are more sessions than are read");
    assert!(
        find(&trace, "statement:st-1").is_some(),
        "{:#?}",
        trace.gaps
    );
}

#[test]
fn a_cancelled_step_without_evidence_is_known_to_be_cancelled() {
    let repo = Repo::new();
    let mut supervisor = two_steps(&repo);
    supervisor.dag.nodes[0].status = NodeStatus::Cancelled;
    supervisor.dag.nodes[0].finished_at_ms = Some(5);
    save_supervisor(&supervisor).expect("save");
    let (trace, _, _) = repo.read(Selectors {
        campaign_id: Some("camp-1".into()),
        node_id: Some("impl".into()),
        ..Selectors::default()
    });
    let step = find(&trace, "campaign:camp-1/impl").expect("the step");
    assert_eq!(step.outcome, Outcome::Unknown);
    let cancelled = ErrorClass::Stage(FailureStage::Cancelled);
    assert_eq!(step.error_class, Some(cancelled));
}
