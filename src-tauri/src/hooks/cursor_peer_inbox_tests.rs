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
    assert_eq!(commands.len(), 4, "{commands:?}");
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

    let mut saw_collision_guard = false;
    let mut saw_command_gate = false;
    let mut peer_inbox_events = Vec::new();

    for (event, command) in commands {
        let words: Vec<&str> = command.split_whitespace().collect();
        assert_eq!(words[0], "waylode-hook", "{event}: {command}");
        assert!(
            SUBCOMMANDS.contains(&words[1]),
            "{event}: waylode-hook does not know {}",
            words[1]
        );
        if event == "preToolUse" {
            match words[1] {
                "collision-guard" => saw_collision_guard = true,
                "command-gate" => saw_command_gate = true,
                other => panic!("unexpected preToolUse subcommand: {other}"),
            }
            continue;
        }
        assert_eq!(words, ["waylode-hook", "peer-inbox"], "{event}: {command}");
        peer_inbox_events.push(event.clone());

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
        saw_collision_guard,
        "cursor-hooks.json must wire collision-guard on preToolUse"
    );
    assert!(
        saw_command_gate,
        "cursor-hooks.json must wire command-gate on preToolUse"
    );
    peer_inbox_events.sort();
    assert_eq!(peer_inbox_events, vec!["postToolUse", "sessionStart"]);
}

#[test]
fn cursor_pre_tool_use_renders_native_permission_on_deny_and_ask_and_empty_on_clean_pass() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let shell_payload = cursor_payload("preToolUse", &repo);
    let input = HookInput::from_value(&shell_payload);
    assert_eq!(input.host, HostKind::Cursor);
    assert_eq!(input.tool_name, "Bash");
    assert_eq!(input.command, "npm test");

    // Clean pass -> empty stdout (None)
    assert_eq!(
        HookOutput::silent().render_for_host_kind(input.host, "preToolUse"),
        None
    );

    // Deny -> permission="deny", user_message, agent_message
    let deny = HookOutput {
        hook_specific_output: Some(decision(
            PRE_TOOL_USE,
            PermissionDecision::Deny,
            "broad pkill blocked".into(),
        )),
        system_message: None,
    };
    let rendered_deny = deny
        .render_for_host_kind(input.host, "preToolUse")
        .expect("deny renders");
    let deny_json: Value = serde_json::from_str(&rendered_deny).unwrap();
    assert_eq!(deny_json["permission"], "deny");
    assert!(deny_json["user_message"]
        .as_str()
        .unwrap()
        .contains("broad pkill blocked"));
    assert!(deny_json["agent_message"]
        .as_str()
        .unwrap()
        .contains("broad pkill blocked"));

    // Ask -> permission="ask", user_message, agent_message
    let ask = HookOutput {
        hook_specific_output: Some(decision(
            PRE_TOOL_USE,
            PermissionDecision::Ask,
            "file dirty in another worktree".into(),
        )),
        system_message: None,
    };
    let rendered_ask = ask
        .render_for_host_kind(input.host, "preToolUse")
        .expect("ask renders");
    let ask_json: Value = serde_json::from_str(&rendered_ask).unwrap();
    assert_eq!(ask_json["permission"], "ask");
    assert!(ask_json["user_message"]
        .as_str()
        .unwrap()
        .contains("file dirty in another worktree"));
    assert!(ask_json["agent_message"]
        .as_str()
        .unwrap()
        .contains("file dirty in another worktree"));
}
