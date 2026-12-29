// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Tests of the Manvi threads, against a stand-in for Manvi.

use super::*;
use crate::harness::protocol::MaviTool;
use crate::mavi::{start_inner, MaviState};
use std::collections::VecDeque;
use std::sync::Mutex;

/// Answers as it was told to, and notes what it was asked.
#[derive(Default)]
struct Fake {
    calls: Mutex<Vec<String>>,
    started: Mutex<Vec<MaviStartParams>>,
    refuse_start: Option<Failure>,
    starts_on: String,
    polls: Mutex<VecDeque<Result<MaviPollResult, Failure>>>,
}

impl Fake {
    fn note(&self, call: String) -> Result<MaviOkResult, Failure> {
        self.calls.lock().unwrap().push(call);
        Ok(MaviOkResult { ok: true })
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn will(&self, poll: Result<MaviPollResult, Failure>) {
        self.polls.lock().unwrap().push_back(poll);
    }
}

impl ManviRpc for Fake {
    fn start(&self, params: &MaviStartParams) -> Result<MaviStartResult, Failure> {
        let _ = self.note("start".into());
        self.started.lock().unwrap().push(params.clone());
        match &self.refuse_start {
            Some(failure) => Err(failure.clone()),
            None => Ok(MaviStartResult {
                session_id: params.session_id.clone(),
                model: self.starts_on.clone(),
            }),
        }
    }

    fn send(&self, params: &MaviSendParams) -> Result<MaviOkResult, Failure> {
        self.note(format!("send {}", params.message))
    }

    fn poll(&self, _: &MaviPollParams) -> Result<MaviPollResult, Failure> {
        let next = self.polls.lock().unwrap().pop_front();
        next.unwrap_or_else(|| Ok(MaviPollResult::default()))
    }

    fn answer(&self, params: &MaviAnswerParams) -> Result<MaviOkResult, Failure> {
        self.note(format!("{} {}", params.decision, params.request_id))
    }

    fn interrupt(&self, _: &MaviControlParams) -> Result<MaviOkResult, Failure> {
        self.note("interrupt".into())
    }

    fn stop(&self, _: &MaviControlParams) -> Result<MaviOkResult, Failure> {
        self.note("stop".into())
    }
}

fn confirmed() -> ManviReviewTarget {
    ManviReviewTarget {
        provider: "anthropic_api".into(),
        model: "some-model".into(),
    }
}

fn request(fake: &Arc<Fake>, repo: &std::path::Path, more: Value) -> StartRequest {
    let mut body = json!({
        "repoPath": repo,
        "mode": "ask",
        "backend": "manvi",
        "manviTarget": confirmed(),
    });
    for (key, value) in more.as_object().unwrap() {
        body[key] = value.clone();
    }
    let mut request: StartRequest = serde_json::from_value(body).unwrap();
    request.manvi = Some(ManviHost::fake(Arc::clone(fake) as Arc<dyn ManviRpc>));
    request
}

/// Runs `check` in a trusted repository, with the setting as given.
fn with_setting(on: bool, check: impl FnOnce(&std::path::Path)) {
    let serial = crate::test_support::env::env_serial();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let config = root.join("config");
    std::fs::create_dir_all(&config).unwrap();
    let _env = crate::test_support::env::bind_env(&serial)
        .set("WAYLODE_CONFIG_DIR", &config)
        .set(
            crate::tool_config::TOOL_CONFIG_ENV,
            config.join("tools.json"),
        )
        .invalidating(crate::tool_config::invalidate_cache);
    let repo = root.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    crate::test_support::git_in(&repo, &["init", "-q"]);
    crate::test_support::trust_repo(&repo);
    let saved = json!({"version": 1, "mavi_manvi_threads": on});
    std::fs::write(config.join("tools.json"), saved.to_string()).unwrap();
    crate::tool_config::invalidate_cache();
    check(&repo);
}

/// Starts under `posture`, and answers the state the thread is in.
fn start(
    request: StartRequest,
    posture: IsolationPosture,
) -> Result<(MaviState, Arc<Session>), String> {
    let policy = crate::isolation::policy::IsolationPolicy {
        posture,
        ..Default::default()
    };
    let state = MaviState::default();
    let summary = start_inner(&state, request, Arc::new(|_, _| {}), None, Some(&policy))
        .map_err(|error| error.into_message())?;
    let session = state
        .get(&summary.id)
        .map_err(|error| error.into_message())?;
    Ok((state, session))
}

fn eventually(done: impl FnMut() -> bool) -> bool {
    crate::test_support::wait_until(Duration::from_secs(20), done)
}

fn lines(out: &[String]) -> Vec<Value> {
    out.iter()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn nothing_is_asked_of_manvi_unless_the_person_turned_it_on() {
    with_setting(false, |repo| {
        let fake = Arc::new(Fake::default());
        let refused = start(request(&fake, repo, json!({})), IsolationPosture::Native)
            .err()
            .unwrap();
        assert_eq!(refused, TURNED_OFF);
        assert!(fake.calls().is_empty());
        assert_eq!(
            status(&WorkbenchState::default()),
            MaviManviStatus::default()
        );
    });
}

#[test]
fn a_start_nobody_watches_or_that_manvi_cannot_hold_to_is_refused() {
    with_setting(true, |repo| {
        let fake = Arc::new(Fake::default());
        for more in [
            json!({"mode": "auto_review"}),
            json!({"mode": "preapproved"}),
            json!({"mode": "bypass", "acknowledged": true}),
            json!({"mode": "ask", "acknowledged": true}),
            json!({"model": "another-model"}),
            json!({"effort": "high"}),
            json!({"resume": "0d235a3d-03cf-44a9-ad04-effb59321456"}),
            json!({"manviTarget": null}),
        ] {
            let what = more.to_string();
            assert!(
                start(request(&fake, repo, more), IsolationPosture::Native).is_err(),
                "{what}"
            );
        }
        for posture in [IsolationPosture::Contained, IsolationPosture::Container] {
            let refused = start(request(&fake, repo, json!({})), posture).err();
            assert_eq!(refused.as_deref(), Some(NOT_NATIVE));
        }
        assert!(require_native(None).is_err(), "a policy that was not read");
        // One that no person started: a race's, a campaign's, another agent's.
        let unasked = |change: fn(&mut StartRequest)| {
            let mut request = request(&fake, repo, json!({}));
            change(&mut request);
            check(&request).is_err()
        };
        assert!(unasked(|request| request.manvi = None));
        assert!(unasked(|request| request.one_of_many = true));
        assert!(unasked(|request| request.parent_key = Some("t".into())));
        assert!(!unasked(|_| {}));
        assert!(fake.calls().is_empty());
    });
}

#[test]
fn a_manvi_without_one_of_the_ops_is_not_used() {
    let mut hello = HelloResult {
        ops: OPS.iter().map(|op| (*op).to_owned()).collect(),
        ..HelloResult::default()
    };
    assert_eq!(supported(&hello), Ok(()));
    hello.ops.pop();
    assert_eq!(supported(&hello), Err(NOT_SUPPORTED.to_owned()));
}

#[test]
fn a_refused_start_says_why_and_is_not_tried_again() {
    with_setting(true, |repo| {
        let refusing = Arc::new(Fake {
            refuse_start: Some(Failure::Refused("unknown provider".into())),
            ..Fake::default()
        });
        let said = start(
            request(&refusing, repo, json!({})),
            IsolationPosture::Native,
        )
        .err()
        .unwrap();
        assert!(said.contains("unknown provider"), "{said}");
        assert_eq!(refusing.calls(), ["start"]);

        // It may have started all the same.
        let slow = Arc::new(Fake {
            refuse_start: Some(Failure::Slow("no answer".into())),
            ..Fake::default()
        });
        assert!(start(request(&slow, repo, json!({})), IsolationPosture::Native).is_err());
        assert_eq!(slow.calls(), ["start", "stop"]);

        // A model the person did not agree to pay for.
        let other = Arc::new(Fake {
            starts_on: "dearer-model".into(),
            ..Fake::default()
        });
        let said = start(request(&other, repo, json!({})), IsolationPosture::Native)
            .err()
            .unwrap();
        assert!(said.contains("dearer-model"), "{said}");
        assert_eq!(other.calls(), ["start", "stop"]);
    });
}

#[test]
fn a_thread_carries_messages_answers_and_the_stop_to_manvi() {
    with_setting(true, |repo| {
        let fake = Arc::new(Fake::default());
        let (_state, session) =
            start(request(&fake, repo, json!({})), IsolationPosture::Native).unwrap();
        {
            let started = fake.started.lock().unwrap();
            assert_eq!(started[0].model.as_deref(), Some("some-model"));
            assert_eq!(started[0].mode, "ask");
            assert_eq!(started[0].provider, "manvi");
        }
        session.send("hello").unwrap();
        assert!(eventually(|| fake.calls().contains(&"send hello".into())));

        let ask = |id: &str| MaviApprovalRequest {
            id: id.into(),
            kind: "web_fetch".into(),
            payload: r#"{"url":"https://example.com"}"#.into(),
        };
        fake.will(Ok(MaviPollResult {
            pending: vec![ask("r1"), ask("r2")],
            ..MaviPollResult::default()
        }));
        assert!(eventually(|| session.summary().pending == 2));
        session.answer("r1", Decision::Deny, None).unwrap();
        assert!(eventually(|| fake.calls().contains(&"deny r1".into())));
        // Manvi takes the other one back.
        fake.will(Ok(MaviPollResult {
            events: vec![MaviEvent {
                cancelled_id: "r2".into(),
                ..MaviEvent::default()
            }],
            ..MaviPollResult::default()
        }));
        assert!(eventually(|| session.summary().pending == 0));
        assert!(session.answer("r2", Decision::Allow, None).is_err());

        session.stop();
        assert!(eventually(|| !session.is_live()));
        assert_eq!(fake.calls().last().map(String::as_str), Some("stop"));
    });
}

#[test]
fn a_manvi_that_is_gone_ends_the_thread_and_nothing_starts_it_again() {
    with_setting(true, |repo| {
        let fake = Arc::new(Fake::default());
        fake.will(Err(Failure::Lost("it exited".into())));
        let (_state, session) =
            start(request(&fake, repo, json!({})), IsolationPosture::Native).unwrap();
        assert!(eventually(|| !session.is_live()));
        assert_eq!(fake.calls(), ["start", "stop"]);
    });
}

#[test]
fn what_manvi_reports_becomes_the_threads_lines() {
    let mut view = View::new();
    let tool = |status: &str| MaviEvent {
        status: status.into(),
        tools: vec![MaviTool {
            id: "t1".into(),
            name: "Read".into(),
            status: status.into(),
            input: r#"{"path":"a.rs"}"#.into(),
            output: "text".into(),
        }],
        ..MaviEvent::default()
    };
    let (out, over) = view.take(&MaviPollResult {
        events: vec![
            MaviEvent {
                text: "Looking".into(),
                ..MaviEvent::default()
            },
            tool("running"),
            tool("completed"),
        ],
        ..MaviPollResult::default()
    });
    assert!(!over, "a tool's status does not end the turn");
    let out = lines(&out);
    let blocks = |kind: &str| -> Vec<Value> {
        out.iter()
            .filter_map(|line| line.pointer("/message/content/0"))
            .filter(|block| block["type"] == kind)
            .cloned()
            .collect()
    };
    assert_eq!(blocks("text")[0]["text"], "Looking");
    assert_eq!(blocks("tool_use").len(), 1, "one call is shown once");
    assert_eq!(blocks("tool_use")[0]["input"]["path"], "a.rs");
    assert_eq!(blocks("tool_result")[0]["is_error"], false);

    let (out, over) = view.take(&MaviPollResult {
        events: vec![MaviEvent {
            status: "failed".into(),
            cost_usd: 0.25,
            ..MaviEvent::default()
        }],
        ..MaviPollResult::default()
    });
    assert!(over);
    let result = &lines(&out)[0];
    assert_eq!(result["type"], "result");
    assert_eq!(result["is_error"], true);
    assert_eq!(result["total_cost_usd"], 0.25);
}

#[test]
fn a_request_is_shown_once_and_closed_when_manvi_drops_it() {
    let mut view = View::new();
    let ask = |payload: &str| MaviApprovalRequest {
        id: "r1".into(),
        kind: "command".into(),
        payload: payload.into(),
    };
    let waiting = MaviPollResult {
        pending: vec![ask(r#"{"command":"cargo test"}"#)],
        ..MaviPollResult::default()
    };
    let (out, _) = view.take(&waiting);
    let shown = lines(&out);
    assert_eq!(shown[0]["request"]["tool_name"], "Bash");
    assert_eq!(shown[0]["request"]["input"]["command"], "cargo test");
    assert!(view.take(&waiting).0.is_empty());

    let (out, _) = view.take(&MaviPollResult {
        dropped_events: 3,
        ..MaviPollResult::default()
    });
    let out = lines(&out);
    assert_eq!(out[0]["type"], "control_cancel_request");
    assert_eq!(out[0]["request_id"], "r1");
    assert_eq!(out[1]["type"], "mavi_notice");

    // What Manvi did not put in fields is kept, so that the check can say it
    // was not read.
    let raw: Value = serde_json::from_str(&approval(&ask("not json"))).unwrap();
    assert_eq!(raw["request"]["input"]["payload"], "not json");
}
