// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `notify` reads the fields it uses and skips the rest of the payload.

use super::notify_input::{read_notify_input, KEPT_FIELDS, MAX_READ_BYTES};
use super::*;
use serde_json::json;
use std::io::{Cursor, Read};

fn post_tool_use(response_bytes: usize) -> String {
    json!({
        "session_id": "abc",
        "hook_event_name": "PostToolUse",
        "cwd": "/work/repo",
        "tool_name": "Bash",
        "tool_input": {"command": "cargo test", "description": "run"},
        "tool_use_id": "toolu_1",
        "tool_response": {"stdout": "x".repeat(response_bytes)},
    })
    .to_string()
}

/// The walk keeps what `from_value` reads: a payload with every kept field
/// and a large unknown one reads as the whole-document parse of the same
/// payload without the unknown one.
#[test]
fn the_walk_reads_what_a_whole_parse_reads() {
    let mut object = serde_json::Map::new();
    for field in KEPT_FIELDS {
        let value = match field {
            "tool_input" => json!({"command": "ls", "file_path": "/a/b", "old_string": "q"}),
            "workspace_roots" | "workspaceRoots" | "workspacePaths" => json!(["/ws/one"]),
            "toolCall" => {
                json!({"id": "tc-1", "name": "run_command", "args": {"CommandLine": "ls"}})
            }
            "fullyIdle" | "continuationActive" => json!(true),
            "invocationNum" => json!(2),
            "cursor_version" => json!("1.2.3"),
            _ => json!(format!("v-{field}")),
        };
        object.insert(field.to_owned(), value);
    }
    let small = Value::Object(object.clone()).to_string();
    object.insert(
        "tool_response".into(),
        json!({"stdout": "y".repeat(300_000)}),
    );
    object.insert("unknown_field".into(), json!([1, 2, {"deep": "z"}]));
    let big = Value::Object(object).to_string();

    let whole = parse_input(&small).unwrap();
    let walked = read_notify_input(Cursor::new(big.into_bytes()), MAX_READ_BYTES).unwrap();
    assert_eq!(walked, whole);
    assert!(!walked.tool_subject.is_empty());
    assert_eq!(walked.message, "v-message");
}

/// The incident: a 5 MiB `tool_response` made the whole payload refuse, and the
/// `tool_finished` that would have cleared the session's question was lost.
#[test]
fn a_five_mib_tool_response_still_reads_its_subject() {
    let body = post_tool_use(5 * 1024 * 1024);
    assert!(body.len() > MAX_INPUT_BYTES);
    assert!(
        read_input(Cursor::new(body.clone().into_bytes())).is_err(),
        "the whole-payload reader still refuses it, which is why notify does not use it"
    );
    let input = read_notify_input(Cursor::new(body.into_bytes()), MAX_READ_BYTES).unwrap();
    assert_eq!(input.tool_name, "Bash");
    assert_eq!(input.tool_use_id, "toolu_1");
    assert_eq!(input.cwd, "/work/repo");
    assert!(!input.tool_subject.is_empty());
    assert_eq!(input.message, "");
}

#[test]
fn a_payload_past_its_limit_reports_with_no_fields() {
    let body = post_tool_use(64 * 1024);
    let input = read_notify_input(Cursor::new(body.into_bytes()), 4096).unwrap();
    assert_eq!(input, HookInput::default());
}

#[test]
fn what_is_not_a_json_object_is_refused() {
    for text in [
        "",
        "   ",
        "{",
        r#"{"cwd":"#,
        "[]",
        "null",
        "42",
        r#""s""#,
        "{]",
    ] {
        assert!(
            read_notify_input(Cursor::new(text.as_bytes().to_vec()), MAX_READ_BYTES).is_err(),
            "accepted {text:?}"
        );
    }
}

/// Accept and reject are the old path's: whitespace after the object is fine,
/// anything else (a second document, a NUL) refuses the payload.
#[test]
fn only_whitespace_may_follow_the_object() {
    for tail in ["\n", "  \t\r\n", "\u{3000}"] {
        let mut body = post_tool_use(10).into_bytes();
        body.extend_from_slice(tail.as_bytes());
        let input = read_notify_input(Cursor::new(body), MAX_READ_BYTES).unwrap();
        assert_eq!(input.tool_use_id, "toolu_1", "{tail:?}");
    }
    for tail in [&b"\n{not json at all"[..], b"\0", b" x", b"{}"] {
        let mut body = post_tool_use(10).into_bytes();
        body.extend_from_slice(tail);
        assert!(
            read_notify_input(Cursor::new(body), MAX_READ_BYTES).is_err(),
            "{tail:?}"
        );
    }
}

/// The least the host needs between the hook's last act and its own timeout to
/// see the process exit.
const EXIT_MARGIN: Duration = Duration::from_millis(250);

/// Every `(notify argument, timeout in seconds)` among `hooks`, a `hooks`
/// object as the plugin manifest or the generated settings carry it.
fn notify_timeouts(hooks: &Value) -> Vec<(String, f64)> {
    let mut found = Vec::new();
    for groups in hooks.as_object().unwrap().values() {
        for group in groups.as_array().unwrap() {
            for hook in group["hooks"].as_array().unwrap() {
                if let Some((_, argument)) = super::notify_routes_tests::command_line(hook)
                    .split_once(" notify ")
                    .map(|(head, tail)| (head.to_owned(), tail.to_owned()))
                {
                    found.push((
                        argument.to_owned(),
                        hook["timeout"].as_f64().expect("timeout"),
                    ));
                }
            }
        }
    }
    found
}

/// The read and the socket report end a margin before the host's `timeout`
/// for the event, so a writer that dribbles to the last moment cannot get the
/// hook killed mid-report. Checked against every notify hook the launch
/// injects, read from the generated settings, and against the plugin's own
/// copies of the same events, read from the manifest: neither is restated.
#[test]
fn the_whole_run_ends_a_margin_before_the_host_timeout() {
    use super::notify_input::{budgets_for, host_timeout, NOTIFY_READ_BUDGET};
    assert_eq!(
        NOTIFY_READ_BUDGET, NOTIFY_BUDGET,
        "the 5 s case is the old budgets"
    );
    assert!(
        NOTIFY_READ_BUDGET < BUDGET,
        "the general read budget is no longer what notify uses"
    );
    let fits = |argument: &str, timeout: f64, whose: &str| {
        let (read, send) = budgets_for(argument);
        assert!(read > Duration::ZERO && send > Duration::ZERO);
        let run = read + send;
        let timeout = Duration::from_secs_f64(timeout);
        assert!(
            run + EXIT_MARGIN <= timeout,
            "{whose} notify {argument}: read {read:?} + send {send:?} leaves under {EXIT_MARGIN:?} of its {timeout:?}"
        );
    };

    let injected = crate::workbench::claude_hook::settings_hooks(std::path::Path::new(
        "/opt/waylode/waylode-hook",
    ))
    .unwrap();
    let entries = notify_timeouts(&injected);
    assert!(entries.len() >= 6, "{entries:?}");
    for (argument, timeout) in &entries {
        // What the launch asks for is what the hook budgets for.
        assert!(
            *timeout <= host_timeout(argument).as_secs_f64(),
            "injected notify {argument} is given {timeout} s, more than the {:?} its run is held to",
            host_timeout(argument)
        );
        fits(argument, *timeout, "injected");
    }
    assert!(entries
        .iter()
        .any(|(a, t)| a == "session_ended" && *t <= 1.0));

    let manifest: Value =
        serde_json::from_str(include_str!("../../../plugins/waylode/hooks/hooks.json")).unwrap();
    let mut shipped = notify_timeouts(&manifest["hooks"]);
    let codex: Value = serde_json::from_str(include_str!(
        "../../../plugins/waylode/hooks/codex-hooks.json"
    ))
    .unwrap();
    shipped.extend(notify_timeouts(&codex["hooks"]));
    assert!(shipped
        .iter()
        .any(|(a, t)| a == "turn_interrupted" && *t <= 3.0));
    assert!(
        shipped.len() >= 10,
        "only {} notify entries read",
        shipped.len()
    );
    for (argument, timeout) in &shipped {
        // The plugin's copy asks for exactly what the hook holds itself to.
        // `session_ended` is the 1 s of the injected copy: a longer
        // per-hook `SessionEnd` timeout makes Claude Code raise its 1.5 s exit
        // budget to match, holding every exit of the session open.
        assert_eq!(
            *timeout,
            host_timeout(argument).as_secs_f64(),
            "plugin notify {argument}"
        );
        fits(argument, *timeout, "plugin");
    }
    // Claude Code's `SessionEnd` budget is 1.5 s unless a hook asks for more
    // (https://code.claude.com/docs/en/hooks, the `timeout` row), so no
    // `SessionEnd` handler, notify or otherwise, may ask for more.
    for handler in manifest["hooks"]["SessionEnd"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|group| group["hooks"].as_array().unwrap())
    {
        let timeout = handler["timeout"].as_f64().expect("timeout");
        assert!(
            timeout <= 1.5,
            "a SessionEnd timeout of {timeout} s raises Claude Code's 1.5 s exit budget"
        );
    }
}

/// A reader that fails is an error, not an empty payload.
#[test]
fn a_reader_that_fails_is_refused() {
    struct Fails;
    impl Read for Fails {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("pipe broke"))
        }
    }
    assert!(read_notify_input(Fails, MAX_READ_BYTES).is_err());
}

#[test]
fn stop_or_notify_past_limit_retains_termination_reason_and_error() {
    use super::notify_input::read_stop_notify_input_within;

    for body in [
        json!({
            "conversationId": "91a8ef12-3456-4789-abcd-ef0123456789",
            "terminationReason": "ERROR",
            "error": "rate limit 429",
            "pad": "x".repeat(64 * 1024),
        })
        .to_string(),
        json!({
            "pad": "x".repeat(64 * 1024),
            "conversationId": "91a8ef12-3456-4789-abcd-ef0123456789",
            "terminationReason": "ERROR",
            "error": "rate limit 429",
        })
        .to_string(),
    ] {
        let input = read_stop_notify_input_within(
            Cursor::new(body.into_bytes()),
            4096,
            Duration::from_secs(2),
        )
        .expect("oversized stop payload parses");
        assert_eq!(input.termination_reason, "ERROR");
        assert_eq!(input.error, "rate limit 429");
        assert_eq!(input.session_id, "91a8ef12-3456-4789-abcd-ef0123456789");
    }
}

/// A question waits for a report from the session that asked, so each host's
/// session id has to survive the walk on the question and on every later
/// report. Claude Code and Codex send `session_id`, Antigravity
/// `conversationId`, and Grok `sessionId` with `session_id` beside it.
#[test]
fn every_report_of_a_host_names_the_session_that_asked() {
    let hosts = [
        json!({"session_id": "S-1"}),
        json!({"conversationId": "S-1", "toolCall": {"name": "run_command", "args": {}}}),
        json!({"sessionId": "S-1", "session_id": "S-1", "hookEventName": "stop"}),
    ];
    let events = [
        ("PermissionRequest", "permission_request"),
        ("Notification", "permission_prompt"),
        ("PostToolUse", "tool_finished"),
        ("Stop", "turn_finished"),
        ("SessionEnd", "session_ended"),
    ];
    for host in &hosts {
        for (hook_event, report) in events {
            let mut body = host.clone();
            body["hook_event_name"] = json!(hook_event);
            body["cwd"] = json!("/work/repo");
            let input =
                read_notify_input(Cursor::new(body.to_string().into_bytes()), MAX_READ_BYTES)
                    .unwrap();
            let event = crate::alerts::bridge::event(report).unwrap();
            let sent: serde_json::Value =
                serde_json::from_str(&notify_payload(event, &input)).unwrap();
            assert_eq!(sent["provider_session_id"], "s-1", "{body}");
        }
    }
}
