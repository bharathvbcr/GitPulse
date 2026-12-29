// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Whole threads against fake agents (shell scripts), started the way the app
//! starts them: what each backend is given, what is kept of what it says, and
//! what becomes of a thread whose agent dies.

use super::delegate::DelegateConsent;
use super::session::{Emit, LastReply, MaviPhase};
use super::*;
use crate::isolation::policy::{IsolationPolicy, IsolationPosture};
use crate::test_support::{git_in, trust_repo, wait_until};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt as _;

const KEY: &str = "0f8e2b9a-1c3d-4e5f-8a6b-7c8d9e0f1a2b";
const PARENT: &str = "1f8e2b9a-1c3d-4e5f-8a6b-7c8d9e0f1a2b";
const LIMIT: Duration = Duration::from_secs(20);

/// Answers a Codex app-server's handshake; each turn runs `on_turn`, a line of
/// shell. The ids are the ones the client counts up.
pub(super) fn codex_script(on_turn: &str, on_thread: &str) -> String {
    format!(
        r#"#!/bin/sh
env > "$(dirname "$0")/env"
n=0
say() {{ printf '%s\n' "$1"; }}
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$(dirname "$0")/asked"
  case "$line" in
    *'"id":'*) n=$((n+1)) ;;
  esac
  case "$line" in
    *'"method":"initialize"'*) say '{{"jsonrpc":"2.0","id":1,"result":{{}}}}' ;;
    *'"method":"thread/start"'*|*'"method":"thread/resume"'*)
      say '{{"jsonrpc":"2.0","id":2,"result":{{"threadId":"thr-1"}}}}'
      {on_thread}
      ;;
    *'"method":"turn/start"'*)
      say "{{\"jsonrpc\":\"2.0\",\"id\":$n,\"result\":{{\"turnId\":\"turn-$n\"}}}}"
      {on_turn}
      ;;
  esac
done
"#
    )
}

pub(super) fn acp_script(on_prompt: &str, on_session: &str) -> String {
    format!(
        r#"#!/bin/sh
env > "$(dirname "$0")/env"
n=0
say() {{ printf '%s\n' "$1"; }}
text() {{ say "{{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{{\"sessionId\":\"s-1\",\"update\":{{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{{\"type\":\"text\",\"text\":\"$1\"}}}}}}}}"; }}
tool() {{ say '{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"s-1","update":{{"sessionUpdate":"tool_call","toolCallId":"t1","title":"Look","kind":"read"}}}}}}'; }}
done_turn() {{ say "{{\"jsonrpc\":\"2.0\",\"id\":$n,\"result\":{{\"stopReason\":\"end_turn\"}}}}"; }}
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$(dirname "$0")/asked"
  case "$line" in
    *'"id":'*) n=$((n+1)) ;;
  esac
  case "$line" in
    *'"method":"initialize"'*) say '{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":1}}}}' ;;
    *'"method":"session/new"'*)
      say '{{"jsonrpc":"2.0","id":2,"result":{{"sessionId":"s-1"}}}}'
      {on_session}
      ;;
    *'"method":"session/prompt"'*)
      {on_prompt}
      ;;
  esac
done
"#
    )
}

/// A trusted repository, a program to run in it, and settings of its own.
struct Bench {
    state: MaviState,
    repo: PathBuf,
    program: PathBuf,
    seen: Arc<Mutex<Vec<(&'static str, Value)>>>,
    _env: crate::test_support::env::EnvBinding<'static>,
    _tmp: tempfile::TempDir,
}

impl Bench {
    fn new(script: &str) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let env = crate::test_support::env::bind_env_owned(crate::test_support::env::env_serial())
            .set("WAYLODE_CONFIG_DIR", root.join("config").to_str().unwrap())
            .set(crate::tool_config::TOOL_CONFIG_ENV, root.join("tools.json"))
            // What a Waylode started from one of its own terminals carries.
            .set(crate::terminal::TERMINAL_SESSION_ENV, "outer-terminal")
            .set(
                crate::terminal::orchestrate::SESSION_TOKEN_ENV,
                "outer-token",
            )
            .set(
                crate::terminal::orchestrate::LEGACY_ORCHESTRATE_CALLER_ENV,
                "outer-caller",
            )
            .invalidating(crate::tool_config::invalidate_cache);
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git_in(&repo, &["init", "-q"]);
        trust_repo(&repo);
        let program = root.join("agent");
        std::fs::write(&program, script).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        crate::tool_config::set_custom_launchers(vec![serde_json::from_value(json!({
            "id": "mine",
            "label": "Mine",
            "binary": program,
            "mode": "acp",
        }))
        .unwrap()])
        .unwrap();
        Self {
            state: MaviState::default(),
            repo,
            program,
            seen: Arc::default(),
            _env: env,
            _tmp: tmp,
        }
    }

    /// The person's switch for delegation by agents, as the settings file has it.
    fn switch_delegation_on(&self) {
        let path = std::env::var_os(crate::tool_config::TOOL_CONFIG_ENV).unwrap();
        let mut settings: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        settings["mcp"]["delegation"] = json!(true);
        std::fs::write(&path, settings.to_string()).unwrap();
        crate::tool_config::invalidate_cache();
        assert!(crate::tool_config::agents_may_delegate());
    }

    fn start(&self, request: StartRequest) -> Result<MaviSummary, CommandError> {
        let sink = Arc::clone(&self.seen);
        let emit: Emit = Arc::new(move |name, value| sink.lock().unwrap().push((name, value)));
        self.state.start_with_options(
            request,
            emit,
            Some(self.program.to_string_lossy().into_owned()),
            Some(&IsolationPolicy {
                posture: IsolationPosture::Native,
                ..Default::default()
            }),
        )
    }

    fn page_request(&self, backend: &str, more: Value) -> StartRequest {
        let mut request = json!({
            "repoPath": self.repo,
            "mode": "ask",
            "backend": backend,
            "threadKey": KEY,
        });
        if backend == "acp" {
            request["launcherId"] = json!("mine");
        }
        for (name, value) in more.as_object().unwrap() {
            request[name] = value.clone();
        }
        serde_json::from_value(request).unwrap()
    }

    fn child(&self, backend: MaviBackend, mode: &str) -> StartRequest {
        StartRequest::for_delegate(
            DelegateStart {
                path: self.repo.to_string_lossy().into_owned(),
                backend,
                launcher_id: (backend == MaviBackend::Acp).then(|| "mine".to_owned()),
                model: None,
                mode: mode.to_owned(),
                child_key: KEY.to_owned(),
                parent_key: PARENT.to_owned(),
                resume: None,
            },
            &DelegateConsent::for_test(),
        )
    }

    /// Starts a thread and waits until its agent has answered.
    fn open(&self, backend: &str) -> String {
        let id = self
            .start(self.page_request(backend, json!({})))
            .unwrap()
            .id;
        self.wait(&id, |s| s.conversation_id.is_some());
        id
    }

    fn wait(&self, id: &str, what: impl Fn(&MaviSummary) -> bool) -> MaviSummary {
        let reached = wait_until(LIMIT, || what(&self.state.summary(id).unwrap()));
        let summary = self.state.summary(id).unwrap();
        assert!(reached, "timed out in {summary:?}");
        summary
    }

    fn turn(&self, id: &str, text: &str) -> Option<LastReply> {
        let turn = self.state.send_prompt(id, text).unwrap();
        self.wait(id, |s| {
            s.phase == MaviPhase::Idle && u64::from(s.turns) == turn
        });
        self.state.last_reply(id).unwrap()
    }

    fn file(&self, name: &str) -> String {
        std::fs::read_to_string(self.program.with_file_name(name)).unwrap()
    }

    /// The one message of `method` the agent was sent.
    fn asked(&self, method: &str) -> Value {
        self.file("asked")
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|message| message["method"] == method)
            .unwrap_or_else(|| panic!("{method} was not sent"))
    }

    /// The agent has ended: its place and its worktree are free again.
    fn assert_freed(&self, backend: &str) {
        assert_eq!(self.state.available_slots(), MAX_LIVE);
        let again = self
            .start(self.page_request(backend, json!({})))
            .expect("the worktree is free");
        self.state.stop_session(&again.id);
        self.wait(&again.id, |s| s.phase == MaviPhase::Ended);
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        stop_all(&self.state);
    }
}

/// A thread names itself by an id, so it is known in its own repository while it
/// runs, and is taken for no more than edit whatever it was started in.
#[test]
fn a_live_thread_of_the_repository_is_known_as_a_caller_and_counts_as_edit_at_most() {
    use crate::agent_start::Caller;
    let bench = Bench::new(&codex_script(":", ":"));
    let app = tauri::test::mock_builder()
        .manage(bench.state.clone())
        .build(crate::context())
        .unwrap();
    let repo = bench.repo.to_string_lossy().into_owned();
    let known = |repo: &str, key: &str| crate::desktop::thread_caller(app.handle(), repo, key);
    assert_eq!(known(&repo, KEY), None, "no thread runs yet");
    let id = bench
        .start(bench.page_request("codex", json!({ "mode": "auto_review" })))
        .unwrap()
        .id;
    bench.wait(&id, |s| s.conversation_id.is_some());
    assert_eq!(known(&repo, KEY), Some(Caller::thread("codex", "edit")));
    assert_eq!(known(&repo, "another-key"), None);
    let elsewhere = bench.repo.with_file_name("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    git_in(&elsewhere, &["init", "-q"]);
    assert_eq!(known(&elsewhere.to_string_lossy(), KEY), None);

    let thread = known(&repo, KEY).unwrap();
    let refused = crate::agent_start::refuse_thread_without_delegation(&thread, true).unwrap_err();
    assert!(refused.starts_with(crate::agent_start::DENIED), "{refused}");
    crate::agent_start::refuse_thread_without_delegation(&thread, false).expect("off is as before");
    std::fs::write(
        std::env::var_os(crate::tool_config::TOOL_CONFIG_ENV).unwrap(),
        r#"{"version":1,"mcp":{"delegation":true}}"#,
    )
    .unwrap();
    crate::tool_config::invalidate_cache();
    crate::agent_start::refuse_thread_without_delegation(&thread, true).expect("it may delegate");

    bench.state.stop_session(&id);
    bench.wait(&id, |s| s.phase == MaviPhase::Ended);
    assert_eq!(known(&repo, KEY), None, "it ended");
}

fn text(reply: Option<LastReply>) -> String {
    reply.expect("the agent said something").text
}

#[test]
fn a_codex_agent_that_dies_in_a_turn_ends_its_thread_and_frees_it() {
    let bench = Bench::new(&codex_script(
        r#"say '{"jsonrpc":"2.0","method":"item/agentMessage/delta","params":{"delta":"Half a"}}'
      exit 3"#,
        ":",
    ));
    let id = bench.open("codex");
    bench.state.send_prompt(&id, "go").unwrap();
    let ended = bench.wait(&id, |s| s.phase == MaviPhase::Ended);
    assert_eq!(ended.exit.as_deref(), Some("exited with code 3"));
    assert!(!ended.exit_ok);
    assert_eq!(ended.last_turn.as_deref(), Some("failed"));
    assert_eq!(text(bench.state.last_reply(&id).unwrap()), "Half a");
    bench.assert_freed("codex");
}

#[test]
fn an_idle_codex_agent_that_is_killed_ends_its_thread() {
    let bench = Bench::new(&codex_script(":", "sleep 0.2; kill -9 $$"));
    let id = bench.open("codex");
    let ended = bench.wait(&id, |s| s.phase == MaviPhase::Ended);
    assert_eq!(ended.exit.as_deref(), Some("stopped by signal 9"));
    assert_eq!(ended.last_turn, None, "no turn was running");
    assert_eq!(bench.state.available_slots(), MAX_LIVE);
}

/// What the agent started can keep its output open after it is gone, so the end
/// of the output is not what tells.
#[test]
fn an_agent_whose_child_holds_its_output_open_still_ends() {
    for backend in ["codex", "acp"] {
        let dies = "sleep 30 & echo $! > \"$(dirname \"$0\")/held\"; exit 4";
        let bench = Bench::new(&match backend {
            "codex" => codex_script(dies, ":"),
            _ => acp_script(dies, ":"),
        });
        let id = bench.open(backend);
        bench.state.send_prompt(&id, "go").unwrap();
        let ended = bench.wait(&id, |s| s.phase == MaviPhase::Ended);
        let held: i32 = bench.file("held").trim().parse().unwrap();
        // SAFETY: the pid of the `sleep` this test's own script started.
        unsafe { libc::kill(held, libc::SIGKILL) };
        assert_eq!(
            ended.exit.as_deref(),
            Some("exited with code 4"),
            "{backend}"
        );
        assert_eq!(ended.last_turn.as_deref(), Some("failed"), "{backend}");
    }
}

#[test]
fn an_acp_agent_that_dies_in_a_turn_or_idle_ends_its_thread_and_frees_it() {
    let bench = Bench::new(&acp_script("text 'Half a'; exit 3", ":"));
    let id = bench.open("acp");
    bench.state.send_prompt(&id, "go").unwrap();
    let ended = bench.wait(&id, |s| s.phase == MaviPhase::Ended);
    assert_eq!(ended.exit.as_deref(), Some("exited with code 3"));
    assert_eq!(ended.last_turn.as_deref(), Some("failed"));
    assert_eq!(text(bench.state.last_reply(&id).unwrap()), "Half a");
    bench.assert_freed("acp");
    drop(bench);

    let bench = Bench::new(&acp_script(":", "sleep 0.2; kill -9 $$"));
    let id = bench.open("acp");
    let ended = bench.wait(&id, |s| s.phase == MaviPhase::Ended);
    assert_eq!(ended.exit.as_deref(), Some("stopped by signal 9"));
    assert_eq!(bench.state.available_slots(), MAX_LIVE);
}

#[test]
fn the_last_reply_of_an_acp_agent_is_its_last_message() {
    let bench = Bench::new(&acp_script(
        r#"case "$line" in
        *second*) text 'Only this.' ;;
        *third*) : ;;
        *) text 'I will look.'; tool; text 'All '; text 'done.' ;;
      esac
      done_turn"#,
        ":",
    ));
    let id = bench.open("acp");
    assert_eq!(bench.state.last_reply(&id).unwrap(), None);
    assert_eq!(text(bench.turn(&id, "first")), "All done.");
    assert_eq!(text(bench.turn(&id, "second")), "Only this.");
    // A silent turn does not answer with the turn before it.
    assert_eq!(bench.turn(&id, "third"), None);
}

/// The answer that ends a turn comes on another path than the text: every piece
/// is in the reply once the thread is idle.
#[test]
fn an_acp_turn_is_not_over_before_its_text_has_arrived() {
    let bench = Bench::new(&acp_script(
        "i=0; while [ $i -lt 1500 ]; do text 'x'; i=$((i+1)); done; done_turn",
        ":",
    ));
    let id = bench.open("acp");
    assert_eq!(text(bench.turn(&id, "go")), "x".repeat(1500));
}

#[test]
fn the_last_reply_of_a_codex_agent_is_its_last_message() {
    let bench = Bench::new(&codex_script(
        r#"say '{"jsonrpc":"2.0","method":"item/agentMessage/delta","params":{"delta":"Loo"}}'
      say '{"jsonrpc":"2.0","method":"item/completed","params":{"item":{"id":"a","type":"agentMessage","text":"Looking."}}}'
      say '{"jsonrpc":"2.0","method":"item/started","params":{"item":{"id":"c","type":"commandExecution","command":"ls"}}}'
      say '{"jsonrpc":"2.0","method":"item/completed","params":{"item":{"id":"b","type":"agentMessage","text":"Fixed it."}}}'
      say '{"jsonrpc":"2.0","method":"turn/completed","params":{"status":"completed"}}'"#,
        ":",
    ));
    let id = bench.open("codex");
    assert_eq!(text(bench.turn(&id, "go")), "Fixed it.");
}

#[test]
fn the_last_reply_of_a_claude_agent_leaves_subagents_out_and_secrets_too() {
    let secret = format!("ghp_{}", "a1B2".repeat(9));
    let bench = Bench::new(&format!(
        r#"#!/bin/sh
echo '{{"type":"system","subtype":"init","session_id":"0d235a3d-03cf-44a9-ad04-effb59321456"}}'
while read -r line; do
  echo '{{"type":"stream_event","parent_tool_use_id":null,"event":{{"type":"content_block_delta","delta":{{"type":"text_delta","text":"The token"}}}}}}'
  echo '{{"type":"assistant","parent_tool_use_id":null,"message":{{"content":[{{"type":"text","text":"The token is {secret}."}}]}}}}'
  echo '{{"type":"stream_event","parent_tool_use_id":"t9","event":{{"type":"content_block_delta","delta":{{"type":"text_delta","text":"a subagent"}}}}}}'
  echo '{{"type":"assistant","parent_tool_use_id":"t9","message":{{"content":[{{"type":"text","text":"a subagent"}}]}}}}'
  echo '{{"type":"result","subtype":"success"}}'
done
"#
    ));
    let id = bench.open("claude");
    let reply = text(bench.turn(&id, "go"));
    assert!(reply.starts_with("The token is "), "{reply}");
    assert!(!reply.contains(&secret), "{reply}");
}

#[test]
fn a_long_reply_is_cut_in_the_middle_and_says_so() {
    let bench = Bench::new(&acp_script(
        "text \"$(head -c 40000 /dev/zero | tr '\\0' a)\"; text ' VERDICT: PASS abc'; done_turn",
        ":",
    ));
    let id = bench.open("acp");
    let reply = bench.turn(&id, "go").unwrap();
    assert!(reply.truncated);
    assert!(reply.text.len() <= crate::delegation::MAX_RESULT_BYTES);
    assert!(reply.text.ends_with("VERDICT: PASS abc"));
}

/// Neither backend inherits who started Waylode; each is given its own thread's
/// identity and the guidance, with delegation in it only once the person
/// switched that on.
#[test]
fn codex_and_acp_agents_act_as_their_own_thread_and_are_given_the_guidance() {
    for (backend, delegates) in [
        ("codex", false),
        ("codex", true),
        ("acp", false),
        ("acp", true),
    ] {
        let bench = Bench::new(&match backend {
            "codex" => codex_script(
                r#"say '{"jsonrpc":"2.0","method":"turn/completed","params":{"status":"completed"}}'"#,
                ":",
            ),
            _ => acp_script("done_turn", ":"),
        });
        if delegates {
            bench.switch_delegation_on();
        }
        let id = bench.open(backend);
        bench.turn(&id, "hello there");
        let env = bench.file("env");
        assert!(
            env.lines()
                .any(|line| line == format!("WAYLODE_ORCHESTRATE_CALLER=ext-mavi-{KEY}")),
            "{backend}: {env}"
        );
        assert!(!env.contains("outer-"), "{backend}: {env}");
        let told = match backend {
            "codex" => bench.asked("thread/start")["params"]["developerInstructions"].clone(),
            _ => {
                let prompt = bench.asked("session/prompt")["params"]["prompt"].clone();
                assert_eq!(prompt[1]["text"], "hello there");
                prompt[0]["text"].clone()
            }
        };
        assert_eq!(told, wire::guidance(delegates), "{backend} {delegates}");
        // The person's line in the timeline is what the person wrote.
        let shown = format!("{:?}", bench.seen.lock().unwrap());
        assert!(shown.contains("hello there"));
        assert!(!shown.contains("waylode_thread_delegate"), "{backend}");
    }
}

#[test]
fn a_resumed_codex_thread_keeps_the_model_that_was_chosen() {
    let bench = Bench::new(&codex_script(":", ":"));
    let id = bench
        .start(bench.page_request(
            "codex",
            json!({ "resume": "thr-1", "model": "gpt-5-codex" }),
        ))
        .unwrap()
        .id;
    bench.wait(&id, |s| s.conversation_id.is_some());
    let params = bench.asked("thread/resume")["params"].clone();
    assert_eq!(params["threadId"], "thr-1");
    assert_eq!(params["model"], "gpt-5-codex");
    assert_eq!(params["sandbox"], "read-only");
    assert_eq!(params["approvalPolicy"], "on-request");
    assert_eq!(params["approvalsReviewer"], "user");
}

/// The person's own Codex setting picks the reviewer where they chose the
/// agent's classifier, and nowhere else.
#[test]
fn codex_is_told_that_the_person_reviews_except_in_auto_review() {
    for (mode, reviewer) in [
        ("ask", Some("user")),
        ("edit", Some("user")),
        ("preapproved", Some("user")),
        ("auto_review", None),
    ] {
        let bench = Bench::new(&codex_script(":", ":"));
        let id = bench
            .start(bench.page_request("codex", json!({ "mode": mode })))
            .unwrap()
            .id;
        bench.wait(&id, |s| s.conversation_id.is_some());
        let params = bench.asked("thread/start")["params"].clone();
        assert_eq!(params["approvalsReviewer"].as_str(), reviewer, "{mode}");
    }
}

#[test]
fn an_acp_thread_takes_only_the_modes_of_the_shared_table() {
    let bench = Bench::new("#!/bin/sh\ntouch \"$(dirname \"$0\")/ran\"\n");
    for more in [
        json!({ "mode": "bypass" }),
        json!({ "mode": "ask", "acknowledged": true }),
        json!({ "mode": "yolo" }),
        json!({ "mode": "" }),
        // It would start a new conversation and call it the old one.
        json!({ "resume": "s-1" }),
    ] {
        let refused = bench.start(bench.page_request("acp", more.clone()));
        assert!(refused.is_err(), "{more}");
    }
    assert!(!bench.program.with_file_name("ran").exists());
    assert!(bench
        .start(bench.page_request("acp", json!({ "mode": "bypass", "acknowledged": true })))
        .is_ok());
}

#[test]
fn a_delegated_thread_says_whose_it_is_and_never_runs_in_bypass() {
    let bench = Bench::new(&acp_script("done_turn", ":"));
    for backend in [MaviBackend::Claude, MaviBackend::Codex, MaviBackend::Acp] {
        let refused = bench.start(bench.child(backend, "bypass")).unwrap_err();
        assert_eq!(refused.message(), DELEGATE_BYPASS_REFUSAL);
    }
    let started = bench.start(bench.child(MaviBackend::Acp, "edit")).unwrap();
    let shown = serde_json::to_value(&started).unwrap();
    assert_eq!(shown["thread_key"], KEY);
    assert_eq!(shown["parent_key"], PARENT);
    assert_eq!(shown["launcher_id"], "mine");
    // It is not told of tools that would only refuse it.
    bench.wait(&started.id, |s| s.conversation_id.is_some());
    bench.turn(&started.id, "go");
    let told = bench.asked("session/prompt")["params"]["prompt"][0]["text"].clone();
    assert_eq!(told, wire::guidance(false));
}

#[test]
fn a_threads_key_finds_its_live_session_first() {
    let bench = Bench::new(&acp_script("done_turn", ":"));
    let first = bench.open("acp");
    assert_eq!(bench.state.summary_for_thread(KEY).unwrap().id, first);
    bench.state.stop_session(&first);
    bench.wait(&first, |s| s.phase == MaviPhase::Ended);
    assert_eq!(bench.state.summary_for_thread(KEY).unwrap().id, first);
    let second = bench.open("acp");
    let found = bench
        .state
        .summary_for_thread(&KEY.to_ascii_uppercase())
        .unwrap();
    assert_eq!(found.id, second);
    assert!(bench.state.summary_for_thread(PARENT).is_none());
}

#[test]
fn returned_results_are_a_turn_the_person_did_not_write() {
    let bench = Bench::new(&acp_script(
        "case \"$line\" in *stay*) : ;; *) done_turn ;; esac",
        ":",
    ));
    let id = bench.open("acp");
    bench.turn(&id, "mine");
    let turn = bench
        .state
        .send_delegation_results(&id, "Results: stay", &|| true)
        .unwrap();
    assert_eq!(turn, 2);
    // Like any other turn it does not cut into a running one.
    assert!(bench
        .state
        .send_delegation_results(&id, "more", &|| true)
        .is_err());
    let (entries, _) = bench.state.get(&id).unwrap().replay(0);
    let origins: Vec<Value> = entries
        .iter()
        .filter_map(|e| serde_json::from_str::<Value>(&e.line).ok())
        .filter(|line| line["type"] == "mavi_user")
        .map(|line| line["origin"].clone())
        .collect();
    assert_eq!(origins, [Value::Null, json!("delegation")]);
    bench.state.interrupt(&id).unwrap();
    assert!(bench.asked("session/prompt").is_object());
}

/// `delegation` has its own copy of the names, for builds without this module.
#[test]
fn delegate_backends_are_named_as_mavi_names_them() {
    use crate::delegation::DelegateBackend;
    for backend in [
        DelegateBackend::Claude,
        DelegateBackend::Codex,
        DelegateBackend::Acp,
    ] {
        assert_eq!(
            serde_json::to_value(backend).unwrap(),
            serde_json::to_value(MaviBackend::from(backend)).unwrap()
        );
    }
}
