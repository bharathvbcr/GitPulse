// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `waylode_thread_*` through the tool dispatcher, up to the app's mailbox.

use crate::delegation::{
    DelegateAsk, DelegateBackend, Delegation, DelegationDelivery, DelegationOutcome,
    DelegationRecord, DelegationRecordState, DelegationReview, DelegationRole, DelegationScope,
    DelegationStatus, DelegationVerdict, ThreadCall, WaitMode, NOT_A_MAVI_THREAD,
};
use crate::desktop::instance::{claim, Claim, Primary};
use crate::mcp::handle_tool_call;
use crate::terminal::orchestrate::{ORCHESTRATE_CALLER_ENV, SESSION_TOKEN_ENV};
use crate::test_support::env::{bind_env, env_serial, EnvBinding, EnvGuard};
use crate::tool_config::{invalidate_cache, TOOL_CONFIG_ENV};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const CALLER: &str = "ext-mavi-0f8e2b9a-1c3d-4e5f-8a6b-7c8d9e0f1a2b";

const DELEGATION_ON: &str = r#"{"version":1,"mcp":{"delegation":true}}"#;

/// A `tools.json` with delegation by agents on: it starts off.
fn delegation_on() -> std::path::PathBuf {
    static DIR: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    let dir = DIR.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("tools.json"), DELEGATION_ON).unwrap();
        dir
    });
    dir.path().join("tools.json")
}

/// The environment the app gives the agent of a Mavi thread, for a person who
/// let agents delegate.
pub(in crate::mcp) fn as_a_mavi_thread(serial: &EnvGuard) -> EnvBinding<'_> {
    bind_env(serial)
        .set(TOOL_CONFIG_ENV, delegation_on())
        .invalidating(invalidate_cache)
        .remove(crate::terminal::TERMINAL_SESSION_ENV)
        .remove(crate::alerts::bridge::SESSION_ENV)
        .remove(SESSION_TOKEN_ENV)
        .set(ORCHESTRATE_CALLER_ENV, CALLER)
}

/// Every thread tool, with arguments that parse.
pub(in crate::mcp) fn calls(repo: &str) -> [(&'static str, Value); 5] {
    [
        (
            "waylode_thread_delegate",
            json!({ "repo_path": repo, "task": "Look", "agent": "claude" }),
        ),
        ("waylode_thread_status", json!({ "repo_path": repo })),
        (
            "waylode_thread_wait",
            json!({ "repo_path": repo, "delegation_ids": ["dlg-1"] }),
        ),
        (
            "waylode_thread_message",
            json!({ "repo_path": repo, "delegation_id": "dlg-1", "message": "Go on" }),
        ),
        (
            "waylode_thread_stop",
            json!({ "repo_path": repo, "delegation_id": "dlg-1" }),
        ),
    ]
}

/// An answer shaped as the app's, with every optional part there.
pub(in crate::mcp) fn sample_answer(call: &ThreadCall) -> Value {
    let d = Delegation {
        id: "dlg-1".into(),
        parent_key: "p".into(),
        child_key: "c".into(),
        session_id: Some("s".into()),
        title: "Look".into(),
        role: DelegationRole::Implementation,
        backend: DelegateBackend::Claude,
        launcher_id: None,
        model: None,
        mode: "edit".into(),
        status: DelegationStatus::Completed,
        task: "Look".into(),
        repo_root: "/r".into(),
        worktree: Some("/r-lane".into()),
        branch: Some("mavi/look-012345".into()),
        base_oid: Some("0".repeat(40)),
        conversation_id: None,
        result: Some("Did it.".into()),
        result_truncated: false,
        error: None,
        delivery: DelegationDelivery::Acknowledged,
        created_at_ms: 1,
        started_at_ms: Some(2),
        finished_at_ms: Some(3),
        turns: 1,
        review_of: None,
        review: Some(DelegationReview {
            verdict: DelegationVerdict::Passed,
            reviewer_id: "dlg-2".into(),
            commit: "1".repeat(40),
            detail: "Read it.".into(),
        }),
        scope: Some(DelegationScope {
            files: vec!["src/a.rs".into()],
            ..Default::default()
        }),
        outcome: Some(DelegationOutcome {
            files: vec!["src/a.rs".into()],
            ..Default::default()
        }),
        record: Some(DelegationRecord {
            state: DelegationRecordState::NotRecorded,
            task_id: None,
            run_id: None,
            reason: Some("Not registered.".into()),
        }),
    };
    // As the app shows it: without the key the child's agent acts as.
    let mut d = serde_json::to_value(d).unwrap();
    d.as_object_mut().unwrap().remove("child_key");
    let many = json!({ "delegations": [d], "results_not_shown": [], "not_listed": 0, "note": "n" });
    match call {
        ThreadCall::Status { .. } => many,
        ThreadCall::Wait { .. } => {
            let mut many = many;
            many["timed_out"] = json!(false);
            many
        }
        ThreadCall::Stop { .. } => json!({ "delegation": d }),
        ThreadCall::Delegate { .. } | ThreadCall::Message { .. } => {
            json!({ "delegation": d, "next": "n" })
        }
    }
}

/// A profile whose mailbox this test owns, or nobody does, and a trusted
/// repository in it.
struct Bench {
    owner: Option<Primary>,
    seen: Arc<Mutex<Vec<(String, ThreadCall)>>>,
    repo: String,
    _profile: tempfile::TempDir,
    _repo: tempfile::TempDir,
}

impl Bench {
    fn new(app: bool) -> Self {
        // Short, for the socket's path.
        let profile = tempfile::Builder::new().prefix("gpt").tempdir().unwrap();
        crate::browser::TEST_PROFILE
            .with(|slot| *slot.borrow_mut() = Some(profile.path().to_path_buf()));
        let repo_dir = tempfile::tempdir().unwrap();
        crate::test_support::git_in(repo_dir.path(), &["init", "-q"]);
        crate::test_support::trust_repo(repo_dir.path());
        let repo = repo_dir.path().canonicalize().unwrap();
        let seen: Arc<Mutex<Vec<(String, ThreadCall)>>> = Arc::default();
        let owner = app.then(|| {
            let Claim::Primary(owner) = claim(profile.path(), Duration::from_secs(2)) else {
                panic!("the test owns its profile's mailbox");
            };
            let seen = Arc::clone(&seen);
            owner.attach_mavi_orchestrate(Arc::new(move |repo, call, _| {
                let answer = sample_answer(&call);
                seen.lock().unwrap().push((repo.to_owned(), call));
                Ok(answer)
            }));
            owner
        });
        Self {
            owner,
            seen,
            repo: repo.to_string_lossy().into_owned(),
            _profile: profile,
            _repo: repo_dir,
        }
    }

    fn seen(&self) -> Vec<(String, ThreadCall)> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        drop(self.owner.take());
        crate::browser::TEST_PROFILE.with(|slot| *slot.borrow_mut() = None);
    }
}

#[test]
fn each_tool_reaches_the_app_as_the_thread_it_runs_in() {
    let bench = Bench::new(true);
    let serial = env_serial();
    let _env = as_a_mavi_thread(&serial);
    for (name, arguments) in calls(&bench.repo) {
        let answer =
            handle_tool_call(name, &arguments).unwrap_or_else(|_| panic!("{name} was refused"));
        assert_eq!(super::misfit(name, &answer), Vec::<String>::new());
        let seen = bench.seen();
        assert_eq!(seen.len(), 1, "{name}");
        assert_eq!(seen[0].0, bench.repo, "{name}");
        assert_eq!(seen[0].1.caller(), CALLER, "{name}");
        assert_eq!(seen[0].1.tool_name(), name);
    }
}

/// Off, and unreadable is off: the five tools are neither listed nor sent to
/// the app.
#[test]
fn the_thread_tools_are_listed_and_sent_only_while_delegation_is_on() {
    let bench = Bench::new(true);
    let serial = env_serial();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("tools.json");
    let _env = as_a_mavi_thread(&serial).set(TOOL_CONFIG_ENV, &file);
    for (text, on) in [
        (r#"{"version":1}"#, false),
        (DELEGATION_ON, true),
        ("{ not json", false),
    ] {
        std::fs::write(&file, text).unwrap();
        invalidate_cache();
        let listed = crate::mcp::offered_tools()
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .filter(|name| name.contains("_thread_"))
            .count();
        assert_eq!(listed, if on { 5 } else { 0 }, "{text}");
        for (name, arguments) in calls(&bench.repo) {
            let answer = handle_tool_call(name, &arguments);
            assert_eq!(answer.is_ok(), on, "{name} {text}: {answer:?}");
            if let Err(refused) = answer {
                assert!(refused.contains("'delegation' tool family"), "{refused}");
            }
        }
        assert_eq!(bench.seen().len(), if on { 5 } else { 0 }, "{text}");
    }
}

#[test]
fn what_is_asked_arrives_as_it_was_asked() {
    let bench = Bench::new(true);
    let serial = env_serial();
    let _env = as_a_mavi_thread(&serial);
    let sent = |name: &str, mut arguments: Value| {
        arguments["repo_path"] = json!(bench.repo);
        handle_tool_call(name, &arguments).unwrap_or_else(|_| panic!("{name} was refused"));
        bench.seen().remove(0).1
    };
    let caller = CALLER.to_owned();
    assert_eq!(
        sent(
            "waylode_thread_delegate",
            json!({
                "task": "Judge it", "agent": "acp", "launcher_id": "mine", "model": "m",
                "mode": "auto_review", "role": "test", "title": "T", "files": ["src/a.rs"],
                "review_of": "dlg-9", "task_id": "ft-1", "force": true,
            })
        ),
        ThreadCall::Delegate {
            caller: caller.clone(),
            request: DelegateAsk {
                task: "Judge it".into(),
                title: Some("T".into()),
                backend: DelegateBackend::Acp,
                launcher_id: Some("mine".into()),
                model: Some("m".into()),
                mode: Some("auto_review".into()),
                role: Some(DelegationRole::Test),
                files: Some(vec!["src/a.rs".into()]),
                review_of: Some("dlg-9".into()),
                task_id: Some("ft-1".into()),
                force: true,
            },
        }
    );
    assert_eq!(
        sent(
            "waylode_thread_wait",
            json!({ "delegation_ids": ["a", "b"], "mode": "all", "timeout_ms": 7 })
        ),
        ThreadCall::Wait {
            caller: caller.clone(),
            delegation_ids: vec!["a".into(), "b".into()],
            mode: WaitMode::All,
            timeout_ms: 7,
        }
    );
    assert_eq!(
        sent(
            "waylode_thread_message",
            json!({ "delegation_id": "a", "message": "Go on", "interrupt": true })
        ),
        ThreadCall::Message {
            caller,
            delegation_id: "a".into(),
            message: "Go on".into(),
            interrupt: true,
        }
    );
}

/// A wait that outlives the server's own limit for a call would mark a result
/// as read that no agent ever saw.
#[test]
fn a_wait_ends_before_the_servers_own_limit() {
    let bench = Bench::new(true);
    let serial = env_serial();
    for (budget, longest) in [("60000", 45_000), ("20000", 10_000)] {
        let _env = as_a_mavi_thread(&serial).set(crate::mcp::CALL_BUDGET_ENV, budget);
        handle_tool_call(
            "waylode_thread_wait",
            &json!({ "repo_path": bench.repo, "delegation_ids": ["a"] }),
        )
        .unwrap();
        let (_, call) = bench.seen().remove(0);
        let ThreadCall::Wait { timeout_ms, .. } = &call else {
            panic!("{call:?}");
        };
        assert_eq!(*timeout_ms, longest);
        let limit = Duration::from_millis(budget.parse().unwrap());
        assert!(call.reply_deadline() < limit);
    }
}

#[test]
fn an_agent_that_is_no_mavi_thread_is_told_what_to_use() {
    let bench = Bench::new(true);
    let serial = env_serial();
    let refused = |what: &str| {
        for (name, arguments) in calls(&bench.repo) {
            let told = handle_tool_call(name, &arguments).expect_err(name);
            assert_eq!(told, NOT_A_MAVI_THREAD, "{name} {what}");
        }
    };
    {
        let _env = as_a_mavi_thread(&serial).remove(ORCHESTRATE_CALLER_ENV);
        refused("from no thread");
    }
    {
        // A terminal has credentials of its own, whoever opened it.
        let _env = as_a_mavi_thread(&serial)
            .set(crate::terminal::TERMINAL_SESSION_ENV, "term-1-1")
            .set(SESSION_TOKEN_ENV, "gpst_probe");
        refused("from a terminal");
    }
    assert!(bench.seen().is_empty());
}

#[test]
fn without_the_app_nothing_is_started_elsewhere() {
    let bench = Bench::new(false);
    let serial = env_serial();
    let _env = as_a_mavi_thread(&serial);
    for (name, arguments) in calls(&bench.repo) {
        let told = handle_tool_call(name, &arguments).expect_err(name);
        assert!(told.contains("could not be reached"), "{name}");
    }
}

#[test]
fn a_child_is_never_offered_bypass_and_the_caller_is_never_an_argument() {
    let serial = env_serial();
    let _env = as_a_mavi_thread(&serial);
    let bypass = json!({ "repo_path": "/r", "task": "t", "agent": "claude", "mode": "bypass" });
    let told = handle_tool_call("waylode_thread_delegate", &bypass).unwrap_err();
    assert!(told.starts_with("invalid arguments for"), "bypass");
    for (name, mut arguments) in calls("/r") {
        arguments["caller"] = json!(CALLER);
        let told = handle_tool_call(name, &arguments).unwrap_err();
        assert!(told.starts_with("invalid arguments for"), "{name}");
    }
}

/// What agents are told up front names only tools they can find.
#[cfg(feature = "gui")]
#[test]
fn the_guidance_names_tools_that_exist() {
    let known: Vec<String> = crate::mcp::tools()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect();
    let said = crate::mavi::wire::guidance(true);
    let named: std::collections::BTreeSet<&str> = said
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|word| word.starts_with("waylode_") && !word.ends_with('_'))
        .collect();
    assert!(named.contains("waylode_thread_delegate"), "{named:?}");
    for name in named {
        assert!(known.iter().any(|tool| tool == name), "{name}");
    }
}
