// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A2A termination and notice behavior through the real hook entry points, in process.
//!
//! Two auto-replying peers (one Claude, one Antigravity) answer every message they are shown.
//! The exchange must end, however the two peers' turns interleave, and an at-limit message may be
//! shown but never continue or wake either host.

use super::*;
use crate::agent_mailbox::Mailbox;
use crate::test_support::git_repo;
use serde_json::json;
use std::time::SystemTime;

const CLAUDE_SID: &str = "c1a0de00-1111-4222-8333-444455556661";
const AGY_SID: &str = "a91a0000-1111-4222-8333-444455556662";
/// Small enough that no other cap (`MAX_CONTINUATIONS`, the mailbox size) is what ends a thread.
const MAX_HOPS: u64 = 3;
/// More rounds than any terminating exchange needs; reaching it is the failure.
const ROUND_GUARD: usize = 12;

fn peer_ids() -> (String, String) {
    (format!("claude:{CLAUDE_SID}"), format!("agy:{AGY_SID}"))
}

thread_local! {
    /// One stand-in agent process per peer, per test thread: a caller is who its ancestor
    /// process says it is, so two peers must be two processes, on every platform.
    static AGENT_PROCESSES: [crate::mcp::a2a::StandInProcess; 2] = [
        crate::mcp::a2a::StandInProcess::spawn(),
        crate::mcp::a2a::StandInProcess::spawn(),
    ];
}

/// The pid of the process standing in for the peer with session `sid`.
fn agent_pid(sid: &str) -> Option<u32> {
    let index = match sid {
        CLAUDE_SID => 0,
        AGY_SID => 1,
        _ => return None,
    };
    Some(AGENT_PROCESSES.with(|procs| procs[index].pid()))
}

fn register(repo: &str, provider: &str, sid: &str) {
    let args = json!({
        "repo_path": repo,
        "provider": provider,
        "surface": "terminal",
        "provider_session_id": sid,
        "pid": agent_pid(sid).expect("every peer has a stand-in process"),
    });
    crate::mcp::parse::<crate::mcp::AgentRegisterArgs>("waylode_agent_register", &args)
        .and_then(crate::mcp::a2a::handle_agent_register)
        .expect("register peer");
}

fn send(repo: &str, extra: serde_json::Value) -> serde_json::Value {
    let mut args = json!({ "repo_path": repo, "body": "ack", "kind": "note" });
    for (key, value) in extra.as_object().expect("object") {
        args[key] = value.clone();
    }
    // The sender's own process is the caller: the process its peer record names, which a hook
    // may have re-recorded since registration. A sender that is no registered peer has none.
    let sender_pid = args["from_peer"]
        .as_str()
        .and_then(|peer| peer.split_once(':'))
        .filter(|(_, sid)| agent_pid(sid).is_some())
        .and_then(|(_, sid)| {
            crate::engine::agent_bus::list_reconciled_peers(repo)
                .ok()?
                .into_iter()
                .find(|p| p.record.provider_session_id.as_deref() == Some(sid))?
                .record
                .pid
        });
    let _ancestor = sender_pid.map(crate::mcp::a2a::TestAncestor::bind);
    crate::mcp::parse::<crate::mcp::AgentSendArgs>("waylode_agent_send", &args)
        .and_then(crate::mcp::a2a::handle_agent_send)
        .expect("send")
}

/// The `(msg_id, from)` of every peer message in text a hook delivered.
fn envelopes(text: &str) -> Vec<(String, String)> {
    let attr = |tag: &str, name: &str| -> String {
        let key = format!("{name}=\"");
        let start = tag.find(&key).map_or(0, |at| at + key.len());
        tag[start..]
            .split('"')
            .next()
            .unwrap_or_default()
            .to_string()
    };
    text.match_indices("<waylode-peer-message ")
        .map(|(at, _)| {
            let tag = &text[at..text[at..].find('>').map_or(text.len(), |end| at + end)];
            (attr(tag, "msg_id"), attr(tag, "from"))
        })
        .collect()
}

fn text_of(output: &HookOutput) -> String {
    output
        .hook_specific_output
        .as_ref()
        .and_then(|specific| specific.additional_context.clone())
        .unwrap_or_default()
}

struct Exchange {
    repo: String,
    mailbox: Mailbox,
    claude: HookInput,
    agy: HookInput,
    agy_stop: HookInput,
    /// Messages shown to either peer, wake or boundary.
    seen: usize,
    /// Continuations or wakes a delivery caused.
    woken: usize,
}

impl Exchange {
    fn reply_to_all(&mut self, replying_as: &str, text: &str) -> bool {
        let shown = envelopes(text);
        for (msg_id, from) in &shown {
            send(
                &self.repo,
                json!({ "from_peer": replying_as, "to_peer": from, "in_reply_to": msg_id }),
            );
        }
        self.seen += shown.len();
        !shown.is_empty()
    }

    /// Claude's `Stop` waiter and agy's `Stop` continuation, which only a wakeable message
    /// can answer.
    fn stops(&mut self) -> bool {
        let (claude_id, agy_id) = peer_ids();
        let mut any = false;
        if let Some(out) =
            claim_stop_continuation(&self.mailbox, &self.agy_stop, Some(Path::new(&self.repo)))
                .expect("agy stop")
        {
            self.woken += 1;
            any |= self.reply_to_all(&agy_id, &text_of(&out));
        }
        if let Err(deliver_error) = deliver::run_in(&self.mailbox, &self.claude, Duration::ZERO) {
            let HookError::Wake(text) = deliver_error else {
                panic!("claude stop failed: {deliver_error:?}");
            };
            self.woken += 1;
            any |= self.reply_to_all(&claude_id, &text);
        }
        any
    }

    /// The boundary hooks of a peer whose turn is already running.
    fn boundaries(&mut self) -> bool {
        let (claude_id, agy_id) = peer_ids();
        let agy_out = peer_inbox_in(&self.mailbox, &self.agy);
        let mut any = self.reply_to_all(&agy_id, &text_of(&agy_out));
        let claude_out = peer_inbox_in(&self.mailbox, &self.claude);
        any |= self.reply_to_all(&claude_id, &text_of(&claude_out));
        any
    }
}

fn hook_input(host: HostKind, event: &str, sid: &str, repo: &str) -> HookInput {
    HookInput {
        host,
        hook_event_name: event.into(),
        session_id: sid.into(),
        cwd: repo.into(),
        ..HookInput::default()
    }
}

impl Exchange {
    /// Registers both peers in `repo` and has Claude open the thread to agy at hop 1.
    fn begin(repo: &str) -> Self {
        register(repo, "claude", CLAUDE_SID);
        register(repo, "agy", AGY_SID);
        let (claude_id, agy_id) = peer_ids();
        let mut agy_stop = hook_input(HostKind::Antigravity, "Stop", AGY_SID, repo);
        agy_stop.termination_reason = "NO_TOOL_CALL".into();
        let exchange = Exchange {
            repo: repo.to_string(),
            mailbox: Mailbox::at_default().expect("mailbox"),
            claude: hook_input(HostKind::Claude, "Stop", CLAUDE_SID, repo),
            agy: hook_input(HostKind::Antigravity, "PostInvocation", AGY_SID, repo),
            agy_stop,
            seen: 0,
            woken: 0,
        };
        let opened = send(
            repo,
            json!({ "from_peer": claude_id, "to_peer": agy_id, "body": "begin", "msg_id": "loop-0",
                    "thread_key": "loop", "max_hops": MAX_HOPS }),
        );
        assert_eq!(opened["mailbox"]["deposited"], true, "{opened}");
        exchange
    }
}

fn bound_env<'a>(
    serial: &'a crate::test_support::env::EnvGuard,
    home: &std::path::Path,
) -> crate::test_support::env::EnvBinding<'a> {
    crate::test_support::env::bind_env(serial)
        .set("HOME", home)
        .set("XDG_CONFIG_HOME", home.join(".config"))
        .remove(crate::alerts::bridge::SESSION_ENV)
        .remove(AGENT_KIND_ENV)
}

/// Registers session `sid` as `provider`, from an agent running in process `pid`.
fn register_as(provider: &str, repo: &str, sid: &str, pid: u32) {
    let _ancestor = crate::mcp::a2a::TestAncestor::bind(pid);
    let args = json!({
        "repo_path": repo, "provider": provider, "surface": "terminal",
        "provider_session_id": sid,
    });
    crate::mcp::parse::<crate::mcp::AgentRegisterArgs>("waylode_agent_register", &args)
        .and_then(crate::mcp::a2a::handle_agent_register)
        .expect("its own session");
}

/// Whether the sender of `msg_id` is told that `reader` read it, and what an inbox read of `reader`
/// still returns.
fn read_state(repo: &str, msg_id: &str, reader: &str) -> (bool, Vec<String>) {
    let args = json!({ "repo_path": repo, "msg_id": msg_id });
    let status = crate::mcp::parse::<crate::mcp::AgentStatusArgs>("waylode_agent_status", &args)
        .and_then(crate::mcp::a2a::handle_agent_status)
        .expect("status");
    let read = status["messages"][0]["recipients"][0]["read"].as_bool();
    let args = json!({ "repo_path": repo, "for_peer": reader, "ack": false });
    let inbox = crate::mcp::parse::<crate::mcp::AgentInboxArgs>("waylode_agent_inbox", &args)
        .and_then(crate::mcp::a2a::handle_agent_inbox)
        .expect("inbox");
    let unread = inbox["messages"].as_array().expect("messages").iter();
    (
        read.expect("the recipient's state"),
        unread
            .map(|m| m["msg_id"].as_str().expect("an id").to_string())
            .collect(),
    )
}

fn recorded_pid(repo: &str, peer_id: &str) -> Option<u32> {
    crate::engine::agent_bus::list_stored_peers(repo)
        .unwrap()
        .into_iter()
        .find(|p| p.peer_id == peer_id)
        .expect(peer_id)
        .pid
}

/// The hooks of an agent in a Manvi tab go by the tab, and the agent registers as what it is.
#[test]
fn a_message_to_the_name_an_agent_gave_itself_is_shown_by_its_hooks() {
    let serial = crate::test_support::env::env_serial();
    let home = tempfile::tempdir().unwrap();
    let _env = bound_env(&serial, home.path()).set(AGENT_KIND_ENV, "manvi");
    let mailbox = Mailbox::at_default().expect("mailbox");
    for provider in ["codex", "claude"] {
        let repo = git_repo();
        let root = repo.path().to_string_lossy().into_owned();
        // Before the hook records the process of this test as another agent's.
        register(&root, "claude", CLAUDE_SID);
        let (claude_id, _) = peer_ids();
        let tab = format!("tab-{provider}");
        let hook = hook_input(HostKind::Claude, "PostToolUse", &tab, &root);
        let shown = || envelopes(&text_of(&peer_inbox_in(&mailbox, &hook)));
        assert!(shown().is_empty());
        let (own, given) = (format!("manvi:{tab}"), format!("{provider}:{tab}"));
        let pid = recorded_pid(&root, &own).expect("the hook records its process");
        register_as(provider, &root, &tab, pid);

        for (to, id) in [(&given, "tab-1"), (&own, "tab-2")] {
            let sent = send(
                &root,
                json!({ "from_peer": claude_id, "to_peer": to, "msg_id": id }),
            );
            assert_eq!(sent["mailbox"]["deposited"], true, "{sent}");
            assert_eq!(read_state(&root, id, to), (false, vec![id.to_string()]));
            assert_eq!(shown(), [(id.to_string(), claude_id.clone())], "{to}");
            assert!(shown().is_empty(), "{to}: once");
            assert_eq!(read_state(&root, id, to), (true, vec![]), "{to}");
        }
    }
}

/// A hook that cannot tell its host is shown what another agent with its session id was sent, and
/// any hook is shown what was sent to one of Claude Code. That agent runs in a process of its own
/// and has not read it.
#[test]
fn what_a_hook_shows_of_another_agents_mail_is_still_unread_by_that_agent() {
    let serial = crate::test_support::env::env_serial();
    for (own, others) in [("claude", ["codex", "grok"]), ("manvi", ["claude", "grok"])] {
        let home = tempfile::tempdir().unwrap();
        let mut env = bound_env(&serial, home.path());
        if own != "claude" {
            env = env.set(AGENT_KIND_ENV, own);
        }
        let repo = git_repo();
        let root = repo.path().to_string_lossy().into_owned();
        let mailbox = Mailbox::at_default().expect("mailbox");
        register(&root, "claude", CLAUDE_SID);
        let (claude_id, _) = peer_ids();
        let hook = hook_input(HostKind::Claude, "PostToolUse", "shared", &root);
        let others = others.map(|kind| (kind, crate::mcp::a2a::StandInProcess::spawn()));
        for (kind, process) in &others {
            let start = crate::workbench::process_birth::started_unix_nanos(process.pid());
            upsert_hook_peer_on(
                repo.path(),
                &hook,
                "working",
                kind,
                "terminal",
                Some(process.pid()),
                start,
                None,
                &[],
            )
            .expect(kind);
        }
        let to = format!("{}:shared", others[0].0);
        let sent = send(
            &root,
            json!({ "from_peer": claude_id, "to_peer": to, "msg_id": "theirs" }),
        );
        assert_eq!(sent["mailbox"]["deposited"], true, "{sent}");
        let shown = envelopes(&text_of(&peer_inbox_in(&mailbox, &hook)));
        assert_eq!(shown, [("theirs".to_string(), claude_id)], "{to}");
        assert!(recorded_pid(&root, &format!("{own}:shared")).is_some());
        let (read, unread) = read_state(&root, "theirs", &to);
        assert!(!read, "{to}");
        // An inbox read as "claude" goes by the session id alone, so it counts what any agent with
        // that id has read.
        if own == "claude" {
            assert_eq!(unread, ["theirs"], "{to}");
        }
        drop(env);
    }
}

/// An agent can name itself before its first hook, or have been resumed in another process since.
#[test]
fn mail_that_waited_for_an_agents_other_name_is_shown_by_its_next_hook() {
    let serial = crate::test_support::env::env_serial();
    let home = tempfile::tempdir().unwrap();
    let _env = bound_env(&serial, home.path()).set(AGENT_KIND_ENV, "manvi");
    let repo = git_repo();
    let root = repo.path().to_string_lossy().into_owned();
    let mailbox = Mailbox::at_default().expect("mailbox");
    register(&root, "claude", CLAUDE_SID);
    let (claude_id, _) = peer_ids();
    for (sid, had_hooks) in [("unhooked", false), ("resumed", true)] {
        let hook = hook_input(HostKind::Claude, "PostToolUse", sid, &root);
        let ended = crate::mcp::a2a::StandInProcess::spawn();
        if had_hooks {
            let start = crate::workbench::process_birth::started_unix_nanos(ended.pid());
            upsert_hook_peer_on(
                repo.path(),
                &hook,
                "working",
                "manvi",
                "terminal",
                Some(ended.pid()),
                start,
                None,
                &[],
            )
            .expect("the hook of the first run");
        }
        register_as("codex", &root, sid, ended.pid());
        drop(ended);
        let to = format!("codex:{sid}");
        let sent = send(
            &root,
            json!({ "from_peer": claude_id, "to_peer": to, "msg_id": sid }),
        );
        assert_eq!(sent["mailbox"]["deposited"], true, "{sent}");
        let shown = envelopes(&text_of(&peer_inbox_in(&mailbox, &hook)));
        assert_eq!(shown, [(sid.to_string(), claude_id.clone())], "{sid}");
    }
}

#[test]
fn two_auto_replying_peers_whose_turns_alternate_stop_at_the_hop_limit() {
    let serial = crate::test_support::env::env_serial();
    let home = tempfile::tempdir().unwrap();
    let _env = bound_env(&serial, home.path());
    let repo = git_repo();
    let mut exchange = Exchange::begin(&repo.path().to_string_lossy());

    for round in 0..ROUND_GUARD {
        // Idle peers are woken by what can wake them; a peer whose turn ends shows the rest.
        let progressed = exchange.stops() | exchange.boundaries();
        if !progressed {
            assert_eq!(
                exchange.seen as u64, MAX_HOPS,
                "the thread ends once the message at the limit was shown and answered into the bus"
            );
            assert_eq!(
                exchange.woken as u64,
                MAX_HOPS - 1,
                "only messages under the limit may wake a host"
            );
            return;
        }
        assert!(round + 1 < ROUND_GUARD, "the exchange never ended");
    }
    panic!("the exchange never ended");
}

#[test]
fn two_auto_replying_peers_that_are_both_mid_turn_stop_at_the_hop_limit() {
    let serial = crate::test_support::env::env_serial();
    let home = tempfile::tempdir().unwrap();
    let _env = bound_env(&serial, home.path());
    let repo = git_repo();
    let mut exchange = Exchange::begin(&repo.path().to_string_lossy());

    // No stop and no wake: both peers keep working and only ever see what their boundary hooks show.
    for _ in 0..ROUND_GUARD {
        if !exchange.boundaries() {
            assert_eq!(
                exchange.seen as u64, MAX_HOPS,
                "every message up to the limit is shown once, and the reply to the last one is not"
            );
            return;
        }
    }
    panic!("two peers that never stop kept the thread going past its hop limit");
}

#[test]
fn a_message_at_its_hop_limit_is_shown_but_never_continues_or_wakes_either_host() {
    let serial = crate::test_support::env::env_serial();
    let home = tempfile::tempdir().unwrap();
    let _env = bound_env(&serial, home.path());
    let repo = git_repo();
    let repo_path = repo.path().to_string_lossy().into_owned();
    register(&repo_path, "claude", CLAUDE_SID);
    register(&repo_path, "agy", AGY_SID);
    let (claude_id, agy_id) = peer_ids();
    let mailbox = Mailbox::at_default().unwrap();
    for (to, sid) in [(&agy_id, AGY_SID), (&claude_id, CLAUDE_SID)] {
        let sent = send(
            &repo_path,
            json!({ "from_peer": "claude:elsewhere", "to_peer": to, "thread_key": format!("limit-{sid}"),
                    "hop": 2, "max_hops": 2, "msg_id": format!("at-limit-{sid}") }),
        );
        assert_eq!(sent["mailbox"]["deposited"], true, "{sent}");
    }

    let mut agy_stop = hook_input(HostKind::Antigravity, "Stop", AGY_SID, &repo_path);
    agy_stop.termination_reason = "NO_TOOL_CALL".into();
    assert!(
        claim_stop_continuation(&mailbox, &agy_stop, Some(repo.path()))
            .unwrap()
            .is_none(),
        "agy's stop must not continue on an at-limit message"
    );
    assert!(matches!(
        deliver::run_in(
            &mailbox,
            &hook_input(HostKind::Claude, "Stop", CLAUDE_SID, &repo_path),
            Duration::ZERO
        ),
        Ok(ref out) if out.is_silent()
    ));
    assert_eq!(mailbox.pending(AGY_SID), 1);
    assert_eq!(mailbox.pending(CLAUDE_SID), 1);

    // The running turn is shown both, and agy's PostInvocation does not force a continuation.
    let agy_out = peer_inbox_in(
        &mailbox,
        &hook_input(HostKind::Antigravity, "PostInvocation", AGY_SID, &repo_path),
    );
    assert!(text_of(&agy_out).contains("at-limit-"), "{agy_out:?}");
    assert_eq!(
        agy_out
            .hook_specific_output
            .as_ref()
            .unwrap()
            .hook_event_name,
        "PostInvocation"
    );
    assert_eq!(mailbox.continuation_count(AGY_SID).unwrap(), 0);
    let claude_out = peer_inbox_in(
        &mailbox,
        &hook_input(HostKind::Claude, "PostToolUse", CLAUDE_SID, &repo_path),
    );
    assert!(text_of(&claude_out).contains("at-limit-"), "{claude_out:?}");
}

#[test]
fn a_sender_that_only_uses_hooks_is_shown_the_expiry_notice_at_its_next_prompt() {
    let serial = crate::test_support::env::env_serial();
    let home = tempfile::tempdir().unwrap();
    let _env = bound_env(&serial, home.path());
    let repo = git_repo();
    let repo_path = repo.path().to_string_lossy().into_owned();
    register(&repo_path, "claude", CLAUDE_SID);
    register(&repo_path, "agy", AGY_SID);
    let (claude_id, agy_id) = peer_ids();
    let sent = send(
        &repo_path,
        json!({ "from_peer": claude_id, "to_peer": agy_id, "body": "review please",
                "msg_id": "will-expire", "thread_key": "expiry" }),
    );
    assert_eq!(sent["mailbox"]["deposited"], true, "{sent}");

    // The recipient never reads it: age the pending file past its lifetime.
    let mailbox = Mailbox::at_default().unwrap();
    let dir = mailbox.session_path(AGY_SID).unwrap();
    let pending = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .find(|entry| entry.file_name().to_string_lossy().starts_with("p-"))
        .expect("the pending message file");
    let long_ago = SystemTime::now() - crate::agent_mailbox::PENDING_TTL - Duration::from_secs(120);
    std::fs::File::options()
        .write(true)
        .open(pending.path())
        .unwrap()
        .set_modified(long_ago)
        .unwrap();

    let prompt = hook_input(HostKind::Claude, "UserPromptSubmit", CLAUDE_SID, &repo_path);
    let shown = peer_inbox_in(&mailbox, &prompt);
    let text = text_of(&shown);
    assert!(
        text.contains("Delivery expired") && text.contains("will-expire"),
        "the sender's own prompt boundary must show the notice: {shown:?}"
    );

    // It is a notice at its own limit: shown, never a reason to wake or continue.
    let again = peer_inbox_in(&mailbox, &prompt);
    assert!(again.is_silent(), "shown once: {again:?}");
}

#[test]
fn a_hook_records_the_agent_above_a_shell_not_the_shell() {
    // 100 is the hook, 99 the `sh -c` it runs under, 98 the agent, 50 its terminal.
    let chain = |pid: i32| match pid {
        100 => Some((99, 1000)),
        99 => Some((98, 900)),
        98 => Some((50, 800)),
        50 => Some((1, 100)),
        _ => None,
    };
    assert_eq!(agent_pid_above_hook(100, 99, &chain, &|pid| pid == 98), 98);
    assert_eq!(
        agent_pid_above_hook(100, 99, &chain, &|pid| pid == 99),
        99,
        "an agent that is the parent is the parent"
    );
    assert_eq!(
        agent_pid_above_hook(100, 99, &chain, &|_| false),
        99,
        "no agent above: the parent, as before"
    );
    // A parent that started after its child is a recycled pid, not an ancestor.
    let recycled = |pid: i32| match pid {
        100 => Some((99, 1000)),
        99 => Some((98, 2000)),
        98 => Some((50, 800)),
        _ => None,
    };
    assert_eq!(
        agent_pid_above_hook(100, 99, &recycled, &|pid| pid == 98),
        99
    );
}

#[test]
fn an_expiry_notice_left_in_a_senders_mailbox_never_wakes_its_stop() {
    let serial = crate::test_support::env::env_serial();
    let home = tempfile::tempdir().unwrap();
    let _env = bound_env(&serial, home.path());
    let repo = git_repo();
    let repo_path = repo.path().to_string_lossy().into_owned();
    register(&repo_path, "claude", CLAUDE_SID);
    register(&repo_path, "agy", AGY_SID);
    let (claude_id, agy_id) = peer_ids();
    send(
        &repo_path,
        json!({ "from_peer": claude_id, "to_peer": agy_id, "msg_id": "silent-expiry" }),
    );
    let mailbox = Mailbox::at_default().unwrap();
    let dir = mailbox.session_path(AGY_SID).unwrap();
    let pending = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .find(|entry| entry.file_name().to_string_lossy().starts_with("p-"))
        .expect("the pending message file");
    std::fs::File::options()
        .write(true)
        .open(pending.path())
        .unwrap()
        .set_modified(
            SystemTime::now() - crate::agent_mailbox::PENDING_TTL - Duration::from_secs(120),
        )
        .unwrap();

    crate::mcp::a2a::settle_expired_delivery_notices_in(&mailbox, &repo_path);
    assert_eq!(
        mailbox.pending(CLAUDE_SID),
        1,
        "the notice was left for the sender"
    );
    let stop = hook_input(HostKind::Claude, "Stop", CLAUDE_SID, &repo_path);
    assert!(
        matches!(deliver::run_in(&mailbox, &stop, Duration::ZERO), Ok(ref out) if out.is_silent()),
        "a notice must not wake the sender's Stop"
    );
    assert_eq!(
        mailbox.pending(CLAUDE_SID),
        1,
        "and it stays pending for the boundary"
    );
}

#[test]
fn the_recorded_agent_pid_matches_the_session_scans_caller_or_the_parent() {
    // Whatever agent (if any) runs this test process, the walk the hook uses and the session
    // scan's own caller resolution must agree; an always-false classifier would fail wherever an
    // agent is above the test, and pass vacuously only where there is none.
    let me = std::process::id();
    let (ppid, _) = crate::sysload::procscan::parent_of(me as i32).expect("own parent");
    let Ok(scan) = crate::sysload::procscan::observe_sessions_with_caller() else {
        return;
    };
    let expected = scan.caller.map_or(ppid as u32, |caller| caller.pid as u32);
    let walked = agent_pid_above_hook(
        me,
        ppid as u32,
        &crate::sysload::procscan::parent_of,
        &crate::sysload::procscan::is_agent_process,
    );
    assert_eq!(walked, expected);
}
