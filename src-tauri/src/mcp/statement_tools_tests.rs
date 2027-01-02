// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Statements from an offer to a verdict, each agent its own process.

use super::super::a2a::TestAncestor;
use super::super::a2a_identity_tests::Agent;
use super::super::a2a_tests::trusted_git_repo;
use super::super::parse;
use super::*;
use crate::engine::agent_bus::read_thread_messages;
use crate::test_support::env;

const LEAD_SID: &str = "aaaaaaaa-1111-4111-8111-111111111111";
const WORKER_SID: &str = "bbbbbbbb-2222-4222-8222-222222222222";
const JUDGE_SID: &str = "cccccccc-3333-4333-8333-333333333333";

struct Team {
    _dir: tempfile::TempDir,
    repo: String,
    lead: Agent,
    worker: Agent,
    judge: Agent,
}

impl Team {
    fn new() -> Self {
        let (dir, repo) = trusted_git_repo();
        let join = |sid: &str, role: &str| Agent::join(&repo, sid, json!({"role": role}));
        let lead = join(LEAD_SID, "lead");
        let worker = join(WORKER_SID, "builder");
        let judge = join(JUDGE_SID, "judge");
        Self {
            _dir: dir,
            repo,
            lead,
            worker,
            judge,
        }
    }

    fn offer(&self, by: &Agent, to: &Agent, id: &str, statements: Value) -> Result<Value, String> {
        let args = json!({
            "repo_path": self.repo, "from_peer": by.peer_id, "to_peer": to.peer_id,
            "title": "Finish the parser", "acceptance": ["parser tests pass"], "handoff_id": id,
            "statements": statements,
        });
        by.try_call("waylode_agent_handoff", args)
    }

    fn act(&self, by: &Agent, action: &str, id: &str, statements: Value) -> Result<Value, String> {
        let args = json!({
            "repo_path": self.repo, "action": action, "handoff_id": id, "actor_peer": by.peer_id,
            "result_summary": "as far as it goes", "statements": statements,
        });
        by.try_call("waylode_agent_handoff", args)
    }

    /// A review by `by`, whose process is the one asked, or nobody's when there is none.
    fn review(&self, by: Option<&Agent>, name: &str, id: &str, as_: &str) -> Result<Value, String> {
        let _ancestor = by.map_or_else(TestAncestor::none, |by| TestAncestor::bind(by.pid()));
        let args = json!({
            "repo_path": self.repo, "reviewer": name, "statement_id": id, "status": as_,
            "evidence": "cargo test parser: 3 failed",
        });
        handle_statement_review(parse("waylode_statement_review", &args)?)
    }

    fn list(&self, filter: Value) -> Value {
        let mut args = json!({"repo_path": self.repo});
        for (key, value) in filter.as_object().unwrap() {
            args[key] = value.clone();
        }
        handle_statements(parse("waylode_statements", &args).unwrap()).unwrap()
    }

    fn rows_on(&self, id: &str, kind: &str) -> usize {
        let thread = format!("handoff-{id}");
        let page = read_thread_messages(&self.repo, Some(&thread), None, 0).unwrap();
        page.messages.iter().filter(|m| m.kind == kind).count()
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
fn a_refuted_statement_is_followed_from_an_offer_through_a_result_to_the_next_offer() {
    no_named_session!();
    let team = Team::new();
    let (lead, worker, judge) = (&team.lead, &team.worker, &team.judge);
    let claims = json!([{"text": "VERIFIED: the parser accepts tabs", "evidence": "I ran it"}]);
    let offered = team.offer(lead, worker, "ho-1", claims).unwrap();
    let sent = &offered["envelope"]["statements"][0];
    assert_eq!(sent["id"], "ho-1.o1");
    assert_eq!(sent["status"], "unverified");
    assert_eq!(offered["tainted_statements"], json!([]));
    team.act(worker, "accept", "ho-1", Value::Null).unwrap();
    let found = json!([{"text": "so the lexer is done", "derived_from": ["ho-1.o1"]}]);
    let blocked = team.act(worker, "block", "ho-1", found).unwrap();
    let sent = &blocked["envelope"]["statements"][0];
    assert_eq!(sent["id"], "ho-1.r1");
    assert_eq!(sent["derived_from"], json!(["ho-1.o1"]));

    let done = team
        .review(Some(judge), "judge", "ho-1.o1", "refuted")
        .unwrap();
    assert_eq!(done["statement"]["status"], "refuted");
    assert_eq!(done["statement"]["reviewed_by"], judge.peer_id);
    assert_eq!(done["statement"]["reviewed_session"], JUDGE_SID);
    assert_eq!(done["built_on_it"], json!(["ho-1.r1"]));
    let told: Vec<&Value> = done["notified"].as_array().unwrap().iter().collect();
    assert_eq!(told.len(), 2, "{done}");
    assert_eq!(told[0]["peer_id"], worker.peer_id);
    assert_eq!(told[1]["peer_id"], lead.peer_id, "it was sent the result");
    assert_eq!(done["not_notified_total"], 0);
    assert_eq!(team.rows_on("ho-1", "note"), 2);

    let listed = team.list(json!({"tainted_only": true}));
    assert_eq!(listed["total"], 1);
    assert_eq!(listed["truncated"], false);
    assert_eq!(listed["statements"][0]["statement_id"], "ho-1.r1");
    assert_eq!(listed["statements"][0]["tainted_by"], json!(["ho-1.o1"]));
    let first = team.list(json!({"handoff_id": "ho-1", "limit": 1}));
    assert_eq!((&first["shown"], &first["total"]), (&json!(1), &json!(2)));
    assert_eq!(first["truncated"], true);
    assert_eq!(team.list(json!({"status": "refuted"}))["total"], 1);

    let next = json!([{"text": "the lexer needs no change", "derived_from": ["ho-1.r1"]}]);
    let next = team.offer(lead, judge, "ho-2", next).unwrap();
    assert_eq!(next["tainted_statements_total"], 1, "{next}");
    assert_eq!(next["tainted_statements"][0]["statement_id"], "ho-1.r1");
    assert_eq!(next["tainted_statements"][0]["declared"], true);

    team.review(Some(judge), "judge", "ho-1.o1", "verified")
        .unwrap();
    assert_eq!(team.list(json!({"tainted_only": true}))["total"], 0);
}

/// The refutation came before the offer, so no note of it reaches the one the offer goes to.
#[test]
fn who_accepts_or_reports_on_a_refuted_statement_is_told_in_the_answer() {
    no_named_session!();
    let team = Team::new();
    let (lead, worker, judge) = (&team.lead, &team.worker, &team.judge);
    let claims = json!([{"text": "the parser accepts tabs"}]);
    team.offer(lead, worker, "ho-1", claims).unwrap();
    let clean = team.act(worker, "accept", "ho-1", Value::Null).unwrap();
    assert_eq!(clean["tainted_statements"], json!([]), "{clean}");
    assert_eq!(clean["tainted_statements_total"], 0);
    assert!(clean.get("tainted_statements_note").is_none(), "{clean}");
    team.review(Some(judge), "judge", "ho-1.o1", "refuted")
        .unwrap();

    let built = json!([{"text": "so the lexer is done", "derived_from": ["ho-1.o1"]}]);
    team.offer(worker, judge, "ho-2", built.clone()).unwrap();
    let taken = team.act(judge, "accept", "ho-2", Value::Null).unwrap();
    assert_eq!(taken["tainted_statements_total"], 1, "{taken}");
    let told = &taken["tainted_statements"][0];
    assert_eq!(told["statement_id"], "ho-2.o1");
    assert_eq!(told["tainted_by"], json!(["ho-1.o1"]));
    let note = taken["tainted_statements_note"].as_str().unwrap();
    assert!(note.contains("waylode_statements"), "{note}");
    let list = taken["tainted_statements"].to_string();
    assert!(!list.contains("lexer"), "no text of another agent: {list}");

    let blocked = team.act(worker, "block", "ho-1", built).unwrap();
    assert_eq!(blocked["tainted_statements_total"], 1, "{blocked}");
    let told = &blocked["tainted_statements"][0];
    assert_eq!(told["statement_id"], "ho-1.r1");
    assert_eq!(told["tainted_by"], json!(["ho-1.o1"]));
}

#[test]
fn neither_its_author_nor_somebody_unproven_reviews_a_statement() {
    no_named_session!();
    let team = Team::new();
    let (lead, worker) = (&team.lead, &team.worker);
    let claims = json!([{"text": "the parser accepts tabs"}]);
    team.offer(lead, worker, "ho-1", claims).unwrap();
    let own = |name: &str| {
        team.review(Some(lead), name, "ho-1.o1", "verified")
            .unwrap_err()
    };
    assert!(own(&lead.peer_id).starts_with("statement_own:"));
    assert!(own("lead").starts_with("statement_own:"));
    // A name nobody registered, from the same process.
    let why = own("claude:somebody-else");
    assert!(why.starts_with("statement_unproven:"), "{why}");
    // A second registration of the same process, under another session.
    let second = json!({
        "repo_path": team.repo, "provider": "claude", "surface": "terminal", "pid": lead.pid(),
        "provider_session_id": "dddddddd-4444-4444-8444-444444444444", "role": "second",
    });
    let second = lead.try_call("waylode_agent_register", second).unwrap();
    let second = second["peer"]["peer_id"].as_str().unwrap();
    let why = own(second);
    assert!(why.starts_with("statement_own:"), "{why}");

    let named = team.review(None, "claude:passer-by", "ho-1.o1", "verified");
    assert!(named.unwrap_err().starts_with("statement_unproven:"));
    let borrowed = team.review(Some(worker), &team.judge.peer_id, "ho-1.o1", "verified");
    assert!(borrowed.unwrap_err().contains("sender_spoof_refused"));
    assert_eq!(
        team.list(json!({}))["statements"][0]["status"],
        "unverified"
    );
}

#[test]
fn a_refused_result_leaves_no_statement_and_no_row() {
    no_named_session!();
    let team = Team::new();
    team.offer(&team.lead, &team.worker, "ho-1", Value::Null)
        .unwrap();
    let big = json!({"text": "\"".repeat(512), "evidence": "\"".repeat(512)});
    let why = team
        .act(&team.worker, "fail", "ho-1", json!(vec![big; 16]))
        .unwrap_err();
    assert!(why.contains("over the bus limit"), "{why}");
    let one = json!([{"text": "it cannot be done"}]);
    let why = team.act(&team.judge, "fail", "ho-1", one.clone());
    assert!(why.is_err(), "not its handoff");
    for action in ["accept", "decline", "progress"] {
        let why = team.act(&team.worker, action, "ho-1", one.clone());
        assert!(why.unwrap_err().contains("takes none"), "{action}");
    }

    // The bus takes no more rows, which shows only once the statements are stored.
    let common = crate::engine::git_cli::resolve_git_common_dir(Path::new(&team.repo)).unwrap();
    let bus = common.join("gitpulse/lanes/messages.json");
    let full = std::fs::read_to_string(&bus).unwrap();
    let mut file: Value = serde_json::from_str(&full).unwrap();
    file["next_seq"] = json!((1u64 << 53) - 1);
    std::fs::write(&bus, file.to_string()).unwrap();
    let why = team.act(&team.worker, "fail", "ho-1", one.clone());
    assert!(why.unwrap_err().contains("exhausted"));
    std::fs::write(&bus, full).unwrap();

    assert_eq!(team.list(json!({}))["total"], 0);
    assert_eq!(team.rows_on("ho-1", "result"), 0);
    team.act(&team.worker, "fail", "ho-1", one).unwrap();
    assert_eq!(team.list(json!({}))["total"], 1);
}
