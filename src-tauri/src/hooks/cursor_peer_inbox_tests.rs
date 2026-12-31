// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Cursor's push delivery: the shipped `cursor-hooks.json` registers
//! `waylode-hook peer-inbox` with no `--host` flag, so the host has to come
//! from the payload alone, and the answer has to be Cursor's `additional_context`.

use super::*;
use crate::agent_mailbox::Mailbox;
use crate::test_support::git_in;
use std::time::SystemTime;

const SESSION: &str = "7d1f3b52-44aa-4c0e-9d21-6a0b8e5c1f77";

fn shipped_commands() -> Vec<(String, String)> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("plugins")
        .join("waylode")
        .join("hooks")
        .join("cursor-hooks.json");
    let file: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    file["hooks"]
        .as_object()
        .expect("a hooks object")
        .iter()
        .flat_map(|(event, entries)| {
            entries
                .as_array()
                .expect("an array of hook entries")
                .iter()
                .map(|entry| {
                    (
                        event.clone(),
                        entry["command"].as_str().unwrap().to_string(),
                    )
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

/// A payload shaped as https://cursor.com/docs/hooks documents it. Every hook
/// carries `conversation_id`, `hook_event_name`, `cursor_version` and
/// `workspace_roots`; only `sessionStart` also carries `session_id`, and only
/// the tool hooks carry `cwd`.
fn cursor_payload(event: &str, repo: &std::path::Path) -> Value {
    let root = repo.to_string_lossy();
    let mut payload = json!({
        "conversation_id": SESSION,
        "generation_id": "gen-1",
        "model": "model",
        "hook_event_name": event,
        "cursor_version": "2.0.0",
        "workspace_roots": [root],
    });
    let extra = match event {
        "sessionStart" => json!({
            "session_id": SESSION,
            "is_background_agent": false,
            "composer_mode": "agent",
        }),
        _ => json!({
            "tool_name": "Shell",
            "tool_input": { "command": "npm test" },
            "tool_output": "{}",
            "tool_use_id": "abc123",
            "cwd": root,
            "duration": 5,
        }),
    };
    payload
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    payload
}

#[test]
fn every_shipped_cursor_hook_runs_peer_inbox_and_a_cursor_payload_gets_additional_context() {
    let commands = shipped_commands();
    assert_eq!(commands.len(), 3, "{commands:?}");
    let serial = crate::test_support::env::env_serial();
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git_in(&repo, &["init", "-b", "feat/cursor-inbox"]);
    let _env = crate::test_support::env::bind_env(&serial)
        .set("HOME", &home)
        .set("XDG_CONFIG_HOME", home.join(".config"))
        .remove(crate::alerts::bridge::SESSION_ENV)
        .remove(AGENT_KIND_ENV);

    let mut saw_pre_tool_guard = false;
    for (event, command) in commands {
        let words: Vec<&str> = command.split_whitespace().collect();
        assert!(
            SUBCOMMANDS.contains(&words[1]),
            "{event}: waylode-hook does not know {}",
            words[1]
        );
        if event == "preToolUse" {
            assert_eq!(
                words,
                ["waylode-hook", "collision-guard"],
                "{event}: {command}"
            );
            saw_pre_tool_guard = true;
            continue;
        }
        assert_eq!(words, ["waylode-hook", "peer-inbox"], "{event}: {command}");

        let mailbox = Mailbox::at_default().unwrap();
        mailbox
            .deposit(
                SESSION,
                &format!("human-{event}"),
                "rebase before pushing",
                SystemTime::now(),
            )
            .unwrap();
        let input = HookInput::from_value(&cursor_payload(&event, &repo));
        assert_eq!(
            input.host,
            HostKind::Cursor,
            "{event}: the payload alone names the host"
        );
        let output = peer_inbox_in(&mailbox, &input);
        let rendered = output
            .render_for_host_kind(input.host, &event)
            .unwrap_or_else(|| panic!("{event}: Cursor got no output"));
        let answer: Value = serde_json::from_str(&rendered).unwrap();
        assert!(
            answer["additional_context"]
                .as_str()
                .is_some_and(|text| text.contains("rebase before pushing")),
            "{event}: Cursor reads additional_context, got {rendered}"
        );
        assert_eq!(
            mailbox.pending(SESSION),
            0,
            "{event}: the delivered message is claimed"
        );
    }
    assert!(
        saw_pre_tool_guard,
        "cursor-hooks.json must register preToolUse collision-guard"
    );
}

/// A mailbox goes by the session id alone, so the hooks of another provider's agent that has the
/// same id leave it closed.
#[test]
fn no_hook_opens_the_mailbox_of_another_providers_agent() {
    use crate::agent_mailbox::{EnvelopeProvenance, WaitPool};
    let serial = crate::test_support::env::env_serial();
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let repo = dir.path().join("repo");
    for made in [&home, &repo] {
        std::fs::create_dir_all(made).unwrap();
    }
    git_in(&repo, &["init", "-b", "main"]);
    let mailbox = Mailbox::new(dir.path().join("mail"));
    let input = |sid: &str| HookInput {
        hook_event_name: "PostToolUse".into(),
        session_id: sid.into(),
        cwd: repo.to_string_lossy().into_owned(),
        ..HookInput::default()
    };
    let as_agent = |kind: &str, run: &dyn Fn(&HookInput) -> bool, sid: &str| {
        let _env = crate::test_support::env::bind_env(&serial)
            .set("HOME", &home)
            .set("XDG_CONFIG_HOME", home.join(".config"))
            .set(AGENT_KIND_ENV, kind)
            .remove(crate::alerts::bridge::SESSION_ENV)
            .remove(crate::alerts::bridge::LEGACY_SESSION_ENV);
        run(&input(sid))
    };
    let inbox = |input: &HookInput| {
        let said = peer_inbox_in(&mailbox, input).render_for_host_kind(input.host, "PostToolUse");
        said.is_some_and(|text| text.contains("for codex"))
    };
    let stopped = |input: &HookInput| {
        let limit = Duration::from_millis(50);
        let ended = deliver::run_in_pool(&mailbox, input, limit, WaitPool::Hosted, Some(&repo));
        matches!(ended, Err(HookError::Wake(text)) if text.contains("for codex"))
    };
    let leave = |sid: &str, id: &str| {
        mailbox
            .deposit_with_provenance(
                sid,
                id,
                "for codex",
                EnvelopeProvenance::PeerAgent {
                    msg_id: id.into(),
                    from_peer: "claude:lead".into(),
                    provider: "claude".into(),
                    branch: "main".into(),
                    thread_key: id.into(),
                    hop: 1,
                    max_hops: 6,
                    truncated_in_bus: false,
                    withdrawal: false,
                    labels: Default::default(),
                    repo_root: repo.to_string_lossy().into_owned(),
                    to_provider: "codex".into(),
                },
                SystemTime::now(),
            )
            .unwrap();
    };

    assert!(!as_agent("codex", &inbox, "quiet"), "nothing waits yet");
    let processes = [
        ("codex", crate::mcp::a2a::StandInProcess::spawn()),
        ("cursor", crate::mcp::a2a::StandInProcess::spawn()),
    ];
    type Hook<'a> = &'a dyn Fn(&HookInput) -> bool;
    let hooks: [(&str, Hook); 2] = [("shared-inbox", &inbox), ("shared-stop", &stopped)];
    for (sid, hook) in hooks {
        // Two agents, so two processes. The hooks of a test all run below one.
        for (kind, process) in &processes {
            let pid = process.pid();
            let start = crate::workbench::process_birth::started_unix_nanos(pid);
            let (repo, input, pid) = (&repo, input(sid), Some(pid));
            upsert_hook_peer_on(
                repo,
                &input,
                "idle",
                kind,
                "terminal",
                pid,
                start,
                None,
                &[],
            )
            .expect(kind);
        }
        leave(sid, "msg-1");
        assert!(!as_agent("cursor", hook, sid), "{sid}: not cursor's");
        assert_eq!(mailbox.pending(sid), 1, "{sid}");
        assert!(as_agent("codex", hook, sid), "{sid}: codex reads its own");
        assert_eq!(mailbox.pending(sid), 0, "{sid}");
    }
}

/// A session id that is no UUID belongs to its provider. Only a hook that cannot tell its host, and
/// says "claude", goes by the record that has the id.
#[test]
fn a_hook_updates_the_peer_of_its_own_provider() {
    let serial = crate::test_support::env::env_serial();
    let _env = crate::test_support::env::bind_env(&serial)
        .remove(crate::alerts::bridge::SESSION_ENV)
        .remove(crate::alerts::bridge::LEGACY_SESSION_ENV);
    let dir = crate::test_support::git_repo();
    let input = HookInput {
        session_id: "shared".into(),
        ..HookInput::default()
    };
    let beat = |provider: &str| {
        upsert_hook_peer_on(
            dir.path(),
            &input,
            "idle",
            provider,
            "external_cli",
            None,
            None,
            None,
            &[],
        )
        .unwrap()
    };
    let stored = || -> Vec<(String, String)> {
        read_hook_peers(dir.path())
            .unwrap()
            .into_iter()
            .map(|p| (p.peer_id, p.provider))
            .collect()
    };
    let codex = ("codex:shared".to_string(), "codex".to_string());
    assert_eq!(beat("codex"), codex.0);
    assert_eq!(beat("claude"), codex.0);
    assert_eq!(stored(), std::slice::from_ref(&codex));
    assert_eq!(beat("cursor"), "cursor:shared");
    assert_eq!(
        stored(),
        [codex, ("cursor:shared".to_string(), "cursor".to_string())]
    );
}

/// After a compaction an agent is told what it had claimed and what waits for it, and nothing of
/// another provider's agent with the same session id.
#[test]
fn the_compaction_capsule_leaves_out_another_providers_agent_with_the_session_id() {
    use crate::engine::agent_bus::{self, PeerRichUpsert, PeerUpsert};
    let serial = crate::test_support::env::env_serial();
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let repo = dir.path().join("repo");
    let other = dir.path().join("other");
    for made in [&home, &repo] {
        std::fs::create_dir_all(made).unwrap();
    }
    git_in(&repo, &["init", "-b", "main"]);
    git_in(&repo, &["commit", "--allow-empty", "-m", "init"]);
    let other_path = other.to_string_lossy().into_owned();
    git_in(&repo, &["worktree", "add", "-b", "side", &other_path]);
    let _env = crate::test_support::env::bind_env(&serial)
        .set("HOME", &home)
        .set("XDG_CONFIG_HOME", home.join(".config"))
        .set(AGENT_KIND_ENV, "codex")
        .remove(crate::alerts::bridge::SESSION_ENV)
        .remove(crate::alerts::bridge::LEGACY_SESSION_ENV);
    let root = repo.to_string_lossy().into_owned();

    // Both work in the other checkout, so only the session says which claims are whose.
    let processes = [
        crate::mcp::a2a::StandInProcess::spawn(),
        crate::mcp::a2a::StandInProcess::spawn(),
    ];
    let agents = [("grok", "src/theirs.rs"), ("codex", "src/ours.rs")];
    for ((provider, file), process) in agents.into_iter().zip(&processes) {
        agent_bus::upsert_peer_with_meta(
            &root,
            PeerRichUpsert {
                base: PeerUpsert {
                    provider: provider.into(),
                    surface: "external_cli".into(),
                    provider_session_id: Some("shared".into()),
                    worktree_path: other_path.clone(),
                    pid: Some(process.pid()),
                    proc_start_ns: crate::workbench::process_birth::started_unix_nanos(
                        process.pid(),
                    ),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .unwrap();
        let lane = agent_bus::register_or_update_lane(
            &root,
            &format!("{provider}:shared"),
            "side",
            Some(&other_path),
            &[],
            &[file.to_string()],
            &[],
        )
        .unwrap();
        assert_eq!(lane.session_id.as_deref(), Some("shared"));
    }
    let send = |to: &str, id: &str| {
        let args = json!({
            "repo_path": root, "from_peer": "claude:lead", "to_peer": format!("{to}:shared"),
            "body": format!("for {to}"), "msg_id": id,
        });
        let sent = crate::mcp::parse::<crate::mcp::AgentSendArgs>("waylode_agent_send", &args)
            .and_then(crate::mcp::a2a::handle_agent_send)
            .expect("send");
        assert_eq!(sent["mailbox"]["deposited"], true, "{sent}");
    };
    // More than the capsule shows, and older.
    for n in 0..5 {
        send("grok", &format!("theirs-{n}"));
    }
    send("codex", "ours-1");

    let input = HookInput {
        hook_event_name: SESSION_START.into(),
        session_id: "shared".into(),
        cwd: root.clone(),
        source: "compact".into(),
        ..HookInput::default()
    };
    let brief = run_session_brief_with(&input, Duration::from_secs(5), Duration::from_millis(50))
        .hook_specific_output
        .and_then(|said| said.additional_context)
        .expect("a brief");
    let (capsule, _) = brief
        .split_once("</waylode-compaction-capsule>")
        .expect("the capsule comes first");
    assert!(capsule.contains("src/ours.rs"), "{capsule}");
    assert!(!capsule.contains("src/theirs.rs"), "{capsule}");
    assert!(capsule.contains("[mailbox id=ours-1 "), "{capsule}");
    assert!(!capsule.contains("for grok"), "{capsule}");
}
