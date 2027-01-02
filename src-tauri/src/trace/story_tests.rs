// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A failure and what led to it, written by the code that really writes it: transcripts through the
//! ingest, handoffs, messages and statements through the bus, campaign steps through the runner.
//! Nothing here makes a ledger row by hand, so a field that one side renames fails here.

use super::collect::Selectors;
use super::inputs::InputKind;
use super::report::failure_analysis;
use crate::campaigns::dag::{
    load_supervisor, save_supervisor, CampaignDag, CampaignDagSupervisor, CampaignNode, NodeRole,
};
use crate::campaigns::evidence::TraceCollector;
use crate::campaigns::runner::{
    AgreedCampaign, CampaignAgentRun, CampaignConsent, CampaignLaunch, CampaignNodeLaunchRequest,
    CampaignNodeLauncher, CampaignRunner,
};
use crate::campaigns::{to_dag_view, FailureStage, StepFailure};
use crate::engine::agent_bus::statements::{self, NewStatement, NewStatements, Verdict};
use crate::engine::agent_bus::{
    create_work_handoff, post_peer_message, record_handoff_result, transition_work_handoff_as,
    upsert_peer, HandoffActor, HandoffStatus, MessageOrigin, PeerUpsert, ResultCheck,
    WorkHandoffOffer, DEFAULT_MAX_HOPS,
};
use crate::ledger::ids::{iso8601_utc, now_millis};
use crate::ledger::{record_catch_up, CatchUpRecord};
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// In every text below that is a prompt, a memory, a schema, a title or a statement.
const CANARY: &str = "canary-5b2e";
/// The agent that fails, and one that only checks what others say.
const LAST: usize = 9;
const JUDGE: usize = 10;
/// A subagent of the last one: it has a transcript of its own, under that one's session.
const HELPER: usize = 11;

fn sid(agent: usize) -> String {
    format!("aaaaaaaa-1111-4111-8111-{agent:012}")
}

fn peer(agent: usize) -> String {
    format!("claude:a{agent}")
}

fn actor(agent: usize) -> HandoffActor {
    HandoffActor {
        peer_id: peer(agent),
        session_id: Some(sid(agent)),
        proven: true,
    }
}

/// A repository that eleven agents work in, each with a transcript of its own.
struct World {
    _dir: tempfile::TempDir,
    repo: String,
    corpus: tempfile::TempDir,
    transcripts: RefCell<BTreeMap<usize, String>>,
    lines: Cell<usize>,
    last_ms: Cell<u64>,
    /// How far every transcript's clock is behind.
    behind_ms: Cell<u64>,
}

impl World {
    fn new() -> Self {
        let dir = crate::test_support::git_repo();
        let commit = ["commit", "-q", "--allow-empty", "-m", "base"];
        crate::test_support::git_in(dir.path(), &commit);
        let repo = crate::engine::git_cli::validate_repo(&dir.path().to_string_lossy())
            .expect("a trusted repository")
            .to_string_lossy()
            .into_owned();
        for agent in 0..=JUDGE {
            let registration = PeerUpsert {
                peer_id: Some(peer(agent)),
                provider: "claude".into(),
                surface: "external_cli".into(),
                provider_session_id: Some(sid(agent)),
                worktree_path: repo.clone(),
                ..Default::default()
            };
            upsert_peer(&repo, registration).expect("a peer");
        }
        Self {
            _dir: dir,
            repo,
            corpus: tempfile::tempdir().expect("a folder"),
            transcripts: RefCell::default(),
            lines: Cell::new(0),
            last_ms: Cell::new(0),
            behind_ms: Cell::new(0),
        }
    }

    /// A time that no line and no bus write before it has.
    fn tick(&self) -> u64 {
        let mut now = now_millis();
        while now <= self.last_ms.get() {
            std::thread::sleep(Duration::from_micros(200));
            now = now_millis();
        }
        self.last_ms.set(now);
        now
    }

    fn line(&self, agent: usize, at_ms: u64, rest: &Value) {
        let n = self.lines.replace(self.lines.get() + 1);
        let session = sid(if agent == HELPER { LAST } else { agent });
        let mut line = json!({
            "sessionId": session, "uuid": format!("line-{n}"), "version": "2.1.358",
            "cwd": self.repo, "gitBranch": "main",
            "timestamp": iso8601_utc(at_ms - self.behind_ms.get()),
        });
        for (key, value) in rest.as_object().expect("an object") {
            line[key] = value.clone();
        }
        let mut transcripts = self.transcripts.borrow_mut();
        let text = transcripts.entry(agent).or_default();
        text.push_str(&line.to_string());
        text.push('\n');
    }

    fn asks(&self, agent: usize, text: &str) {
        self.asks_in(agent, "acceptEdits", text);
    }

    fn asks_in(&self, agent: usize, mode: &str, text: &str) {
        let rest = json!({
            "type": "user", "permissionMode": mode,
            "message": { "role": "user", "content": format!("{CANARY} {text}") },
        });
        self.line(agent, self.tick(), &rest);
    }

    fn shows(&self, agent: usize, attachment: &Value) {
        let rest = json!({ "type": "attachment", "attachment": attachment });
        self.line(agent, self.tick(), &rest);
    }

    fn rules(&self, agent: usize, text: &str) {
        let path = format!("{}/CLAUDE.md", self.repo);
        let file =
            json!({ "path": path, "type": "Project", "content": format!("{CANARY} {text}") });
        self.shows(agent, &json!({ "type": "instructions", "files": [file] }));
    }

    fn remembers(&self, agent: usize, text: &str) {
        let content = format!("{CANARY} {text}");
        self.shows(
            agent,
            &json!({ "type": "cowork_memory_context", "content": content }),
        );
    }

    fn loads_tool(&self, agent: usize, name: &str, parameter: &str) {
        let entry = json!({
            "name": name, "description": CANARY,
            "input_schema": { "type": "object", "properties": { parameter: {} } },
        });
        self.shows(
            agent,
            &json!({ "type": "deferred_tools_record", "entries": [entry] }),
        );
    }

    fn runs_on(&self, agent: usize, model: &str) {
        self.shows(
            agent,
            &json!({ "type": "model", "identity": { "modelId": model } }),
        );
    }

    /// Everything a transcript can show of an agent's inputs.
    fn begins(&self, agent: usize) {
        self.asks(agent, "begin");
        self.rules(agent, "the rules");
        self.remembers(agent, "what is known");
        self.loads_tool(agent, "mcp__db__query", "sql");
        self.shows(
            agent,
            &json!({ "type": "prompt_snapshot", "systemPrompt": CANARY }),
        );
        self.runs_on(agent, "model-one");
    }

    /// One tool call and its result; `error` is what it failed with.
    fn calls(&self, agent: usize, tool: &str, input: &Value, error: Option<&str>) {
        let id = format!("call-{}", self.lines.get());
        let block = json!({ "type": "tool_use", "id": id, "name": tool, "input": input });
        let rest = json!({
            "type": "assistant",
            "message": { "id": format!("m-{id}"), "content": [block] },
        });
        self.line(agent, self.tick(), &rest);
        let block = json!({
            "type": "tool_result", "tool_use_id": id, "content": error.unwrap_or("fine"),
            "is_error": error.is_some(),
        });
        let rest = json!({ "type": "user", "message": { "role": "user", "content": [block] } });
        self.line(agent, self.tick(), &rest);
    }

    fn passes(&self, agent: usize, command: &str) {
        self.calls(agent, "Bash", &json!({ "command": command }), None);
    }

    fn fails(&self, agent: usize, command: &str) {
        let error = Some("Exit code 1\n2 tests failed");
        self.calls(agent, "Bash", &json!({ "command": command }), error);
    }

    fn edits(&self, agent: usize, file: &str) {
        let path = format!("{}/{file}", self.repo);
        let input = json!({ "file_path": path, "old_string": "a", "new_string": "b" });
        self.calls(agent, "Edit", &input, None);
    }

    /// `from` offers work to `to`, who accepts it. Its one statement, if any, is `<id>.o1` and is
    /// derived from `derived_from`.
    fn hands_over(&self, from: usize, to: usize, id: &str, says: Option<&[&str]>) {
        self.tick();
        let list = says
            .map(|derived_from| NewStatement {
                text: format!("{CANARY} it is so"),
                evidence: None,
                derived_from: derived_from.iter().map(ToString::to_string).collect(),
            })
            .into_iter()
            .collect();
        let offer = WorkHandoffOffer {
            handoff_id: Some(id.into()),
            title: CANARY.into(),
            summary: CANARY.into(),
            from_peer: peer(from),
            to_peer: peer(to),
            offerer_session: Some(sid(from)),
            statements: NewStatements {
                list,
                by_session: Some(sid(from)),
                by_process: Some(format!("{}:{from}", 1000 + from)),
            },
            ..Default::default()
        };
        create_work_handoff(&self.repo, MessageOrigin::Agent, offer).expect("an offer");
        self.moves(to, id, HandoffStatus::Accepted);
    }

    fn moves(&self, agent: usize, id: &str, next: HandoffStatus) {
        self.tick();
        let (who, origin) = (actor(agent), MessageOrigin::Agent);
        transition_work_handoff_as(&self.repo, origin, &who, id, next, None, None).expect("a move");
    }

    fn ends(&self, agent: usize, id: &str, next: HandoffStatus, verified: bool) {
        self.tick();
        let check = ResultCheck {
            verified,
            commits_ahead: None,
        };
        let (who, words) = (actor(agent), Some(CANARY));
        record_handoff_result(&self.repo, &who, id, next, words, None, check)
            .expect("a result")
            .expect("a record");
    }

    fn judges(&self, statement: &str, verdict: Verdict) {
        self.tick();
        let saw = Some(CANARY);
        let judged = statements::review(&self.repo, &actor(JUDGE), None, statement, verdict, saw);
        assert!(judged.is_ok(), "{:?}", judged.err());
    }

    /// Reads every transcript into the ledger, as the app does.
    fn ingest(&self) {
        for (agent, text) in &*self.transcripts.borrow() {
            let path = self.corpus.path().join(match *agent {
                HELPER => format!("slug/{}/subagents/agent-h1.jsonl", sid(LAST)),
                agent => format!("slug/{}.jsonl", sid(agent)),
            });
            std::fs::create_dir_all(path.parent().expect("a folder")).expect("mkdir");
            std::fs::write(path, text).expect("write");
        }
        let read = crate::ingest::test_transcript_root::with(self.corpus.path(), || {
            crate::ingest::ingest_transcripts(&self.repo)
        });
        assert_eq!(
            (read.error.as_str(), read.skipped_lines),
            ("", 0),
            "{read:?}"
        );
        let pass = CatchUpRecord {
            completed: true,
            ..CatchUpRecord::default()
        };
        record_catch_up(&self.repo, &self.repo, &pass, now_millis()).expect("a pass");
    }

    fn ask(&self, selectors: Selectors) -> Value {
        let answer = failure_analysis(&self.repo, selectors).expect("an answer");
        assert!(!answer.to_string().contains(CANARY), "{answer:#}");
        answer
    }

    /// Why the newest step of the last agent failed.
    fn why(&self) -> Value {
        self.ask(Selectors {
            session_id: Some(sid(LAST)),
            ..Selectors::default()
        })
    }
}

/// Ten agents, each handing its work to the next. The last one takes fifty steps in the shared
/// checkout; `before` runs ahead of each, and the fiftieth fails unless `before` made it fail.
fn ten_agents(says: bool, before: impl Fn(&World, usize)) -> World {
    let world = World::new();
    for agent in 0..LAST {
        world.begins(agent);
        world.passes(agent, "cargo build");
        let source = agent.checked_sub(1).map(|before| format!("ho-{before}.o1"));
        let sources: Vec<&str> = source.as_deref().into_iter().collect();
        let id = format!("ho-{agent}");
        world.hands_over(agent, agent + 1, &id, says.then_some(&sources[..]));
    }
    world.begins(LAST);
    for step in 1..50 {
        before(&world, step);
        world.passes(LAST, &format!("step {step}"));
    }
    before(&world, 50);
    world
}

fn suspects(answer: &Value) -> Vec<(&str, &str, &str)> {
    answer["suspects"]
        .as_array()
        .expect("a list")
        .iter()
        .map(|s| {
            (
                s["category"].as_str().unwrap_or_default(),
                s["step"].as_str().unwrap_or_default(),
                s["confidence"].as_str().unwrap_or_default(),
            )
        })
        .collect()
}

fn gaps(answer: &Value) -> String {
    answer["gaps"].to_string()
}

fn first(answer: &Value) -> (&str, &str) {
    let list = suspects(answer);
    let (category, _, confidence) = *list.first().unwrap_or_else(|| panic!("{answer:#}"));
    (category, confidence)
}

#[test]
fn step_fifty_fails_on_the_one_input_that_changed() {
    type Change = fn(&World);
    let cases: [(&str, usize, Change, &str, &str); 5] = [
        (
            "prompt",
            50,
            |w| w.asks(LAST, "something else"),
            "prompt",
            "medium",
        ),
        (
            "rules",
            31,
            |w| w.rules(LAST, "other rules"),
            "memory",
            "medium",
        ),
        (
            "memory",
            50,
            |w| w.remembers(LAST, "what changed"),
            "memory",
            "high",
        ),
        (
            "model",
            40,
            |w| w.runs_on(LAST, "model-two"),
            "model",
            "medium",
        ),
        (
            "model, late",
            50,
            |w| w.runs_on(LAST, "model-two"),
            "model",
            "high",
        ),
    ];
    for (name, at, change, category, confidence) in cases {
        let world = ten_agents(false, |world, step| {
            if step == at {
                change(world);
            }
            if step == 50 {
                world.fails(LAST, "step 50");
            }
        });
        world.ingest();
        let answer = world.why();
        assert_eq!(first(&answer), (category, confidence), "{name}: {answer:#}");
        let suspect = &answer["suspects"][0];
        assert_eq!(
            answer["first_divergence"]["step"], suspect["step"],
            "{name}"
        );
        assert_eq!(suspect["status"], "suspected");
        assert_eq!(answer["failure"]["label"], "Bash: step 50");
        assert_eq!(answer["failure"]["error_class"], "command_failed");
        // The commit is the one input a transcript does not show.
        assert_eq!(
            answer["failure"]["inputs"]["missing"],
            json!(["code_state"])
        );
        assert!(gaps(&answer).contains("input code_state was not observed"));
        let shown_by = answer["failure"]["inputs"]["shown_by"].to_string();
        assert!(!shown_by.contains("unknown"), "{shown_by}");
        let changed = suspects(&answer)
            .iter()
            .filter(|(c, ..)| {
                ["prompt", "memory", "model", "tool_schema", "permission"].contains(c)
            })
            .count();
        assert_eq!(changed, 1, "{name}: {answer:#}");
    }
}

/// Instruction files and saved memory are both `memory`. Each is there from the start and neither
/// changes, and shown one after the other they are not a change.
#[test]
fn memory_that_two_kinds_of_record_show_is_not_a_change_of_memory() {
    let world = ten_agents(false, |world, step| match step {
        20 => world.rules(LAST, "the rules"),
        30 => world.remembers(LAST, "what is known"),
        49 => world.rules(LAST, "the rules"),
        50 => {
            world.remembers(LAST, "what is known");
            world.fails(LAST, "step 50");
        }
        _ => {}
    });
    world.ingest();
    let answer = world.why();
    assert!(
        suspects(&answer).iter().all(|(c, ..)| *c != "memory"),
        "{answer:#}"
    );
}

#[test]
fn a_changed_tool_schema_is_suspected_only_as_far_as_the_record_shows_it() {
    let bad = Some("InputValidationError: mcp__db__query failed");
    let world = ten_agents(false, |world, step| {
        if step == 31 {
            world.loads_tool(LAST, "mcp__db__query", "statement");
        }
        if step == 50 {
            world.calls(LAST, "mcp__db__query", &json!({ "sql": CANARY }), bad);
        }
    });
    world.ingest();
    let answer = world.why();
    assert_eq!(answer["failure"]["error_class"], "schema_validation");
    assert_eq!(first(&answer), ("tool_schema", "medium"), "{answer:#}");
    let suspect = &answer["suspects"][0];
    assert!(suspect["label"]
        .as_str()
        .is_some_and(|label| label.contains("tool_schema (deferred_tools_record)")));
    assert!(suspect["evidence"]
        .to_string()
        .contains("may only mean that other tools were loaded"));
    assert_eq!(answer["first_divergence"]["step"], suspect["step"]);

    // The same difference says little about a command that failed.
    for (at, expected) in [(31, None), (50, Some("low"))] {
        let world = ten_agents(false, |world, step| {
            if step == at {
                world.loads_tool(LAST, "mcp__mail__send", "to");
            }
            if step == 50 {
                world.fails(LAST, "step 50");
            }
        });
        world.ingest();
        let answer = world.why();
        let found = suspects(&answer);
        let found = found.iter().find(|(c, ..)| *c == "tool_schema");
        assert_eq!(found.map(|(.., confidence)| *confidence), expected);
        assert_eq!(answer["first_divergence"], Value::Null, "{answer:#}");
    }
}

#[test]
fn a_disputed_statement_is_found_behind_nine_handoffs() {
    let world = ten_agents(true, |world, step| {
        if step == 50 {
            world.fails(LAST, "step 50");
        }
    });
    world.ingest();
    // Before anybody checks, each is no more than unverified.
    let answer = world.why();
    let found = suspects(&answer);
    assert!(
        found.iter().any(|(c, ..)| *c == "statement") && found.iter().all(|(.., c)| *c == "low"),
        "{answer:#}"
    );

    world.judges("ho-0.o1", Verdict::Refuted);
    let answer = world.why();
    let found = suspects(&answer);
    assert_eq!(
        found[0],
        ("statement", "statement:ho-0.o1", "high"),
        "{answer:#}"
    );
    assert_eq!(answer["suspects"][0]["session_id"], sid(0));
    assert_eq!(answer["first_divergence"]["step"], "statement:ho-0.o1");
    // What was derived from it, through every handoff, rests on it.
    assert_eq!(found[1], ("statement", "statement:ho-1.o1", "medium"));
    assert!(found.contains(&("statement", "statement:ho-8.o1", "medium")));
    // Nine statements and the two weak ones of any failed command.
    assert_eq!(answer["suspects_total"], 11);
    assert_eq!(answer["gaps_total"], 1, "{}", gaps(&answer));

    // A verdict that is taken back clears them all.
    world.judges("ho-0.o1", Verdict::Verified);
    let answer = world.why();
    assert!(suspects(&answer)
        .iter()
        .all(|(_, step, c)| *step != "statement:ho-0.o1" && *c == "low"));
}

#[test]
fn a_result_that_failed_or_that_nobody_verified_is_behind_what_was_built_on_it() {
    for (next, verified, expected) in [
        (HandoffStatus::Failed, false, Some("medium")),
        (HandoffStatus::Declined, false, Some("medium")),
        (HandoffStatus::Completed, false, Some("low")),
        (HandoffStatus::Completed, true, None),
    ] {
        let world = ten_agents(false, |world, step| {
            if step == 20 {
                let offer = WorkHandoffOffer {
                    handoff_id: Some("sub".into()),
                    title: CANARY.into(),
                    summary: CANARY.into(),
                    from_peer: peer(LAST),
                    to_peer: peer(3),
                    offerer_session: Some(sid(LAST)),
                    ..Default::default()
                };
                create_work_handoff(&world.repo, MessageOrigin::Agent, offer).expect("an offer");
            }
            if step == 40 {
                if next == HandoffStatus::Declined {
                    world.moves(3, "sub", next);
                } else {
                    world.moves(3, "sub", HandoffStatus::Accepted);
                    world.ends(3, "sub", next, verified);
                }
            }
            if step == 50 {
                world.fails(LAST, "step 50");
            }
        });
        world.ingest();
        let answer = world.why();
        let found = suspects(&answer);
        let handoff = found.iter().find(|(c, ..)| *c == "handoff");
        let expected = expected.map(|confidence| ("handoff", "handoff:sub", confidence));
        assert_eq!(handoff.copied(), expected, "{next:?}: {answer:#}");
        if let Some(expected) = expected {
            assert_eq!(found[0], expected, "{next:?}: {answer:#}");
        }
    }
}

#[test]
fn files_that_another_agent_changed_come_first() {
    let world = ten_agents(false, |world, step| {
        // Before the last step that passed, so it did not break that one.
        if step == 10 {
            world.edits(5, "early.rs");
        }
        if step == 50 {
            world.edits(4, "shared.rs");
            world.fails(LAST, "step 50");
        }
    });
    world.ingest();
    let answer = world.why();
    assert_eq!(first(&answer), ("code", "medium"), "{answer:#}");
    let suspect = &answer["suspects"][0];
    assert_eq!(suspect["session_id"], sid(4));
    assert!(suspect["label"]
        .as_str()
        .is_some_and(|l| l.contains("shared.rs")));
    assert!(!answer.to_string().contains("early.rs"));
}

/// The true reason stays first beside what else happened in an ordinary session.
#[test]
fn what_broke_step_fifty_comes_first_also_beside_harmless_changes_and_passing_steps() {
    type Before = fn(&World, usize);
    let messages: Before = |world, step| {
        if step != 50 {
            return;
        }
        for _ in 0..40 {
            world.tick();
            post_peer_message(
                &world.repo,
                MessageOrigin::Agent,
                &peer(3),
                Some(&peer(LAST)),
                None,
                "note",
                CANARY,
                None,
                None,
                1,
                DEFAULT_MAX_HOPS,
            )
            .expect("a message");
        }
        world.edits(4, "shared.rs");
    };
    let cases: [(&str, Before, &str, &str, &str); 5] = [
        (
            "another command passed after the edit",
            |world, step| {
                if step == 47 {
                    world.passes(LAST, "cargo test");
                    world.edits(4, "shared.rs");
                }
            },
            "code",
            "low",
            "shared.rs",
        ),
        (
            "an edit by a subagent of the same session",
            |world, step| {
                if step == 50 {
                    world.edits(HELPER, "shared.rs");
                }
            },
            "code",
            "medium",
            "shared.rs",
        ),
        (
            "forty messages from a peer",
            messages,
            "code",
            "medium",
            "shared.rs",
        ),
        (
            "an early change of the permission mode",
            |world, step| match step {
                5 => world.asks_in(LAST, "default", "go on"),
                50 => world.edits(4, "shared.rs"),
                _ => {}
            },
            "code",
            "medium",
            "shared.rs",
        ),
        (
            "an early change of the rules",
            |world, step| match step {
                31 => world.rules(LAST, "other rules"),
                50 => world.asks(LAST, "something else"),
                _ => {}
            },
            "prompt",
            "medium",
            "inputs seen: prompt",
        ),
    ];
    for (name, before, category, confidence, label) in cases {
        let world = ten_agents(false, |world, step| {
            before(world, step);
            if step == 50 {
                world.fails(LAST, "cargo test");
            }
        });
        world.ingest();
        let answer = world.why();
        assert_eq!(first(&answer), (category, confidence), "{name}: {answer:#}");
        let suspect = &answer["suspects"][0];
        assert!(
            suspect["label"].as_str().is_some_and(|l| l.contains(label)),
            "{name}: {answer:#}"
        );
        assert_eq!(answer["truncated"], false, "{name}: {answer:#}");
        assert!(
            !gaps(&answer).contains("were not read"),
            "{name}: {answer:#}"
        );
    }
}

#[test]
fn when_nothing_changed_the_answer_has_no_strong_suspect_and_no_divergence() {
    let world = ten_agents(false, |world, step| {
        if step == 50 {
            world.fails(LAST, "step 50");
        }
    });
    world.ingest();
    let answer = world.why();
    assert_eq!(
        suspects(&answer)
            .iter()
            .map(|(c, _, confidence)| (*c, *confidence))
            .collect::<Vec<_>>(),
        [("code", "low"), ("tool_call", "low")],
        "{answer:#}"
    );
    assert_eq!(answer["first_divergence"], Value::Null);
    assert_eq!(answer["truncated"], false);
}

#[test]
fn inputs_that_no_transcript_showed_are_each_named_as_missing() {
    let world = World::new();
    world.passes(LAST, "one");
    world.fails(LAST, "two");
    world.ingest();
    let answer = world.why();
    for kind in InputKind::ALL {
        let gap = format!(
            "input {} was not observed at the failed step or at the last step that passed",
            kind.as_str()
        );
        assert!(gaps(&answer).contains(&gap), "{gap}: {answer:#}");
    }
    assert_eq!(answer["first_divergence"], Value::Null);
    assert!(suspects(&answer).iter().all(|(.., c)| *c == "low"));
}

#[test]
fn two_agents_that_hand_work_to_each_other_form_a_cycle_that_ends() {
    let world = World::new();
    world.passes(0, "one");
    world.hands_over(0, 1, "there", Some(&[]));
    world.passes(1, "two");
    world.hands_over(1, 0, "back", Some(&["there.o1"]));
    for (from, to) in [(0, 1), (1, 0), (0, 1)] {
        post_peer_message(
            &world.repo,
            MessageOrigin::Agent,
            &peer(from),
            Some(&peer(to)),
            Some("handoff-there"),
            "note",
            CANARY,
            None,
            None,
            1,
            DEFAULT_MAX_HOPS,
        )
        .expect("a message");
    }
    world.fails(1, "three");
    world.ingest();
    world.judges("there.o1", Verdict::Refuted);
    let answer = world.ask(Selectors {
        session_id: Some(sid(1)),
        ..Selectors::default()
    });
    assert_eq!(
        suspects(&answer)[0],
        ("statement", "statement:there.o1", "high"),
        "{answer:#}"
    );
    assert!(
        !gaps(&answer).contains("was not found"),
        "{}",
        gaps(&answer)
    );
}

#[test]
fn steps_that_a_clock_set_back_puts_after_the_failure_are_said_to_be_left_out() {
    let world = World::new();
    world.begins(LAST);
    world.passes(LAST, "one");
    world.rules(LAST, "other rules");
    world.passes(LAST, "two");
    world.behind_ms.set(60_000);
    world.fails(LAST, "three");
    world.ingest();
    let answer = world.why();
    assert_eq!(answer["failure"]["label"], "Bash: three");
    assert!(
        gaps(&answer).contains("are dated after it, so they were not examined"),
        "{answer:#}"
    );
}

#[test]
fn ten_thousand_rows_are_read_in_bounds_and_the_cut_is_said() {
    let world = World::new();
    let now = now_millis();
    for agent in 0..=LAST {
        world.begins(agent);
        let at = world.tick();
        for n in 0..1100 {
            let id = format!("toolu-{agent}-{n}");
            let input = json!({ "command": format!("step {n}") });
            let block = json!({ "type": "tool_use", "id": id, "name": "Bash", "input": input });
            let message = json!({ "id": format!("m-{id}"), "content": [block] });
            let call = json!({ "type": "assistant", "message": message });
            world.line(agent, at, &call);
            let failed = agent == LAST && n == 1099;
            let block = json!({
                "type": "tool_result", "tool_use_id": id, "is_error": failed,
                "content": if failed { "Exit code 1" } else { "fine" },
            });
            let message = json!({ "role": "user", "content": [block] });
            let result = json!({ "type": "user", "message": message });
            world.line(agent, at, &result);
        }
        if agent < LAST {
            world.hands_over(agent, agent + 1, &format!("ho-{agent}"), Some(&[]));
        }
    }
    world.ingest();
    world.judges("ho-1.o1", Verdict::Refuted);
    let started = Instant::now();
    let answer = world.why();
    let took = started.elapsed();
    eprintln!(
        "11000 rows written in {} ms, read in {took:?}",
        now_millis() - now
    );
    assert!(took < Duration::from_secs(20), "{took:?}");
    assert_eq!(
        suspects(&answer)[0],
        ("statement", "statement:ho-1.o1", "high"),
        "{answer:#}"
    );
    assert_eq!(answer["truncated"], true);
    assert!(gaps(&answer).contains("older rows were not read: session.command of session"));
    assert!(gaps(&answer).contains("steps were not examined"));
    for (list, most) in [("suspects", 10), ("gaps", 20)] {
        assert!(answer[list].as_array().is_some_and(|l| l.len() <= most));
    }
    assert!(answer.to_string().len() < 64 * 1024);
}

// ── campaigns ────────────────────────────────────────────────────────────────────────

type Agent = dyn Fn(&CampaignNodeLaunchRequest) -> CampaignAgentRun + Send + Sync;

struct StandIn(Box<Agent>);

impl CampaignNodeLauncher for StandIn {
    fn run(
        &self,
        req: CampaignNodeLaunchRequest,
        _limit: Duration,
        _cancel: &AtomicBool,
    ) -> CampaignAgentRun {
        (self.0)(&req)
    }
}

/// What is seen of an agent with the session of `agent` that makes `calls`, each with what it
/// failed with, if it did and if it ended.
fn seen(agent: usize, calls: &[(&str, Option<Option<&str>>)]) -> crate::campaigns::AgentTrace {
    let mut seen = TraceCollector::new(true);
    let init = json!({
        "type": "system", "subtype": "init", "session_id": sid(agent), "model": "model-one",
        "permissionMode": "dontAsk",
    });
    seen.feed(&init.to_string(), now_millis());
    for (n, (command, result)) in calls.iter().enumerate() {
        let id = format!("toolu-c{agent}-{n}");
        let input = json!({ "command": command });
        let block = json!({ "type": "tool_use", "id": id, "name": "Bash", "input": input });
        let line = json!({ "type": "assistant", "message": { "content": [block] } });
        seen.feed(&line.to_string(), now_millis());
        let Some(error) = result else { continue };
        let block = json!({
            "type": "tool_result", "tool_use_id": id, "is_error": error.is_some(),
            "content": error.unwrap_or("fine"),
        });
        let line = json!({ "type": "user", "message": { "content": [block] } });
        seen.feed(&line.to_string(), now_millis());
    }
    seen.trace()
}

fn head(worktree: &str) -> String {
    let oid =
        crate::test_support::git_stdout(std::path::Path::new(worktree), &["rev-parse", "HEAD"]);
    oid.trim().to_string()
}

/// Runs a campaign of an author step, a check of it and a last check with `agent` in place of the
/// agents, and waits for its end.
fn campaign(
    world: &World,
    agent: impl Fn(&CampaignNodeLaunchRequest) -> CampaignAgentRun + Send + Sync + 'static,
) {
    let node = |id: &str, after: &[&str], role| {
        let after = after.iter().map(ToString::to_string).collect();
        let mut node = CampaignNode::new(id, id, after, "claude", role);
        node.title = format!("{CANARY} {id}");
        node
    };
    let mut supervisor = CampaignDagSupervisor::new(CampaignDag {
        id: "camp".into(),
        title: CANARY.into(),
        repo_path: world.repo.clone(),
        base_oid: head(&world.repo),
        max_concurrency: 1,
        nodes: vec![
            node("impl", &[], NodeRole::Author),
            node("review", &["impl"], NodeRole::Verifier),
            node("final", &["review"], NodeRole::Verifier),
        ],
        created_at_ms: world.tick(),
        updated_at_ms: now_millis(),
    })
    .expect("a campaign");
    supervisor.run.target_branch = Some("main".into());
    save_supervisor(&supervisor).expect("save");
    let runner = Arc::new(CampaignRunner::new());
    let agreed = AgreedCampaign::of(&to_dag_view(&supervisor, false));
    let launch = CampaignLaunch {
        launcher: Arc::new(StandIn(Box::new(agent))),
        consent: CampaignConsent::from_acknowledgement(Some(true)).expect("consent"),
        route: crate::harness::host_route::app_route_for_tests(),
    };
    runner
        .start_campaign(&world.repo, "camp", &agreed, launch)
        .expect("a start");
    let over = crate::test_support::wait_until(Duration::from_secs(60), || {
        !runner.is_live(&world.repo, "camp")
    });
    assert!(over, "the campaign is still running");
}

fn implemented(
    req: &CampaignNodeLaunchRequest,
    trace: crate::campaigns::AgentTrace,
) -> CampaignAgentRun {
    let file = std::path::Path::new(&req.worktree_path).join("feature.txt");
    std::fs::write(file, "done\n").expect("write");
    CampaignAgentRun {
        reply: Ok("Implemented.".into()),
        still_running: None,
        trace,
    }
}

fn of_step(node: Option<&str>) -> Selectors {
    Selectors {
        campaign_id: Some("camp".into()),
        node_id: node.map(str::to_string),
        ..Selectors::default()
    }
}

#[test]
fn a_rejected_commit_points_to_its_author_and_a_blocked_step_to_the_one_that_failed() {
    let world = World::new();
    // The agent that will review was told something that turns out to be wrong.
    world.hands_over(0, 2, "ho", Some(&[]));
    campaign(&world, |req| match req.node_id.as_str() {
        "impl" => implemented(req, seen(1, &[("cargo test", Some(None))])),
        _ => CampaignAgentRun {
            reply: Ok(format!("No.\nVERDICT: FAIL {}", head(&req.worktree_path))),
            still_running: None,
            trace: seen(2, &[("cargo test", Some(Some("Exit code 1")))]),
        },
    });
    let answer = world.ask(of_step(None));
    assert_eq!(
        answer["failure"]["step"], "campaign:camp/review",
        "{answer:#}"
    );
    assert_eq!(answer["failure"]["error_class"], "verdict_fail");
    assert_eq!(answer["failure"]["session_id"], sid(2));
    assert_eq!(answer["failure"]["inputs"]["seen"]["model"], "model-one");
    let found = suspects(&answer);
    assert_eq!(
        found[0],
        ("code", "campaign:camp/impl", "high"),
        "{answer:#}"
    );
    assert!(found.contains(&("tool_call", "tool:toolu-c2-0", "low")));
    assert!(found.contains(&("statement", "statement:ho.o1", "low")));
    // Both steps ran on the same files and the same model; each has its own prompt and commit.
    assert_eq!(answer["first_divergence"], Value::Null, "{answer:#}");
    assert!(!gaps(&answer).contains("input memory was"));

    world.judges("ho.o1", Verdict::Refuted);
    let answer = world.ask(of_step(None));
    assert_eq!(
        suspects(&answer)[0],
        ("statement", "statement:ho.o1", "high")
    );

    // The newest failure of the repository is the same step, by its ledger row.
    let newest = world.ask(Selectors::default());
    assert_eq!(newest["failure"]["step"], "campaign:camp/review");

    let blocked = world.ask(of_step(Some("final")));
    assert_eq!(blocked["failure"]["step"], "campaign:camp/final");
    let (first, rest) = (suspects(&blocked), gaps(&blocked));
    assert_eq!(
        first[0],
        ("code", "campaign:camp/review", "high"),
        "{blocked:#}"
    );
    assert!(blocked["suspects"][0]["evidence"][0]
        .as_str()
        .is_some_and(|why| why.contains("never ran")));
    assert!(!rest.contains("input "), "{rest}");
    assert_eq!(blocked["first_divergence"]["step"], "campaign:camp/review");
}

#[test]
fn a_campaign_step_that_ran_out_of_time_shows_the_call_it_was_in() {
    let world = World::new();
    let secret = format!("ghp_{}", "a1B2".repeat(9));
    let said = secret.clone();
    campaign(&world, move |req| CampaignAgentRun {
        reply: Err(StepFailure {
            stage: FailureStage::Timeout,
            // Words that would be another class, and a secret.
            message: format!("permission denied for {said}"),
        }),
        still_running: None,
        trace: {
            assert_eq!(req.node_id, "impl");
            seen(1, &[("ls", Some(None)), ("sleep 900", None)])
        },
    });
    // The agent's own transcript was read as well: each call is one step.
    world.ingest();
    let answer = world.ask(of_step(Some("impl")));
    assert_eq!(answer["failure"]["error_class"], "timeout", "{answer:#}");
    assert!(!answer.to_string().contains(&secret), "{answer:#}");
    let found = suspects(&answer);
    assert_eq!(found[0], ("environment", "campaign:camp/impl", "high"));
    assert_eq!(found[1], ("tool_call", "tool:toolu-c1-1", "medium"));
    assert_eq!(answer["suspects"][1]["label"], "Bash: sleep 900");
    assert!(found.iter().all(|(c, ..)| *c != "permission"));
}

#[test]
fn a_step_is_still_explained_from_its_row_when_the_campaigns_record_is_gone() {
    let world = World::new();
    campaign(&world, |req| match req.node_id.as_str() {
        "impl" => implemented(req, seen(1, &[])),
        _ => CampaignAgentRun {
            reply: Ok("I am not sure.".into()),
            still_running: None,
            trace: seen(2, &[]),
        },
    });
    let with = world.ask(Selectors::default());
    assert_eq!(with["failure"]["error_class"], "verdict_unreadable");
    let path = crate::campaigns::resolve_campaign_dag_path(&world.repo, "camp").expect("a path");
    std::fs::remove_file(path).expect("remove");
    assert!(load_supervisor(&world.repo, "camp")
        .expect("read")
        .is_none());
    for selectors in [Selectors::default(), of_step(None), of_step(Some("review"))] {
        let without = world.ask(selectors);
        assert_eq!(
            without["failure"]["step"], "campaign:camp/review",
            "{without:#}"
        );
        assert_eq!(without["failure"]["error_class"], "verdict_unreadable");
        assert_eq!(without["failure"]["session_id"], sid(2));
        assert!(suspects(&without).contains(&("code", "campaign:camp/impl", "low")));
        assert!(gaps(&without).contains("the record of campaign:camp/review can't be read"));
    }
    assert!(failure_analysis(
        &world.repo,
        Selectors {
            campaign_id: Some("other".into()),
            ..Selectors::default()
        }
    )
    .is_err());
}
