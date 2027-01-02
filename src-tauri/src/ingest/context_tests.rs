// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The inputs and failures a transcript shows, through a whole pass into a
//! ledger: what is recorded, that none of the text is, and that a line read
//! again is one row.

use super::*;
use crate::ledger::LedgerEvent;
use crate::trace::inputs::{InputKind, InputSet};
use serde_json::{json, Value};

/// In every text a transcript below holds that must not be stored.
const CANARY: &str = "SYNTHETIC-CANARY";

struct Fixture {
    _repo: tempfile::TempDir,
    repo: String,
    corpus: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let fixture = Self::without_git();
        crate::test_support::git_in(std::path::Path::new(&fixture.repo), &["init", "-b", "main"]);
        fixture
    }

    /// A directory that is no clone, so it can hold no key.
    fn without_git() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let repo = crate::test_support::canonical_slash_path(dir.path()).unwrap();
        Self {
            repo: repo.to_str().unwrap().to_string(),
            _repo: dir,
            corpus: tempfile::tempdir().unwrap(),
        }
    }

    fn write(&self, rel: &str, lines: &[Value]) -> std::path::PathBuf {
        let path = self.corpus.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
        std::fs::write(&path, text).unwrap();
        path
    }

    fn pass(&self) -> CatchUp {
        test_transcript_root::with(self.corpus.path(), || ingest_transcripts(&self.repo))
    }

    fn rows(&self, action: &str) -> Vec<LedgerEvent> {
        let mut rows = ledger::tail(&self.repo, 0, 1000).unwrap();
        rows.retain(|row| row.action == action);
        rows
    }

    fn line(&self, uuid: &str, second: u32, rest: Value) -> Value {
        let mut line = json!({
            "sessionId": "S1", "uuid": uuid, "version": "2.1.358", "cwd": self.repo,
            "gitBranch": "main", "timestamp": format!("2026-09-01T12:00:{second:02}.000Z"),
        });
        for (key, value) in rest.as_object().unwrap() {
            line[key] = value.clone();
        }
        line
    }

    fn prompt(&self, uuid: &str, second: u32, prompt_id: &str, text: &str) -> Value {
        self.line(
            uuid,
            second,
            json!({
                "type": "user", "promptId": prompt_id, "permissionMode": "acceptEdits",
                "message": { "role": "user", "content": text },
            }),
        )
    }

    fn attachment(&self, uuid: &str, second: u32, attachment: Value) -> Value {
        self.line(
            uuid,
            second,
            json!({ "type": "attachment", "attachment": attachment }),
        )
    }

    fn call(&self, second: u32, id: &str, tool: &str, input: Value) -> Value {
        self.line(
            &format!("call-{id}"),
            second,
            json!({
                "type": "assistant",
                "message": { "id": format!("m-{id}"), "content": [
                    { "type": "tool_use", "id": id, "name": tool, "input": input }
                ]},
            }),
        )
    }

    fn result(&self, second: u32, id: &str, text: &str, is_error: bool) -> Value {
        self.line(
            &format!("result-{id}"),
            second,
            json!({
                "type": "user", "promptId": "P1",
                "message": { "role": "user", "content": [
                    { "type": "tool_result", "tool_use_id": id, "content": text, "is_error": is_error }
                ]},
            }),
        )
    }

    /// Every cursor is lost, so the next pass reads everything again.
    fn forget(&self, path: &std::path::Path) {
        ledger::forget_transcripts(&self.repo, &self.repo, &[ledger::transcript_key(path)])
            .unwrap();
    }
}

fn detail(row: &LedgerEvent) -> Value {
    serde_json::from_str(row.detail_json.as_deref().unwrap()).unwrap()
}

fn inputs(row: &LedgerEvent) -> InputSet {
    InputSet::from_json(&detail(row)["inputs"])
}

/// A turn of a real shape: a prompt, every attachment that shows an input, a
/// command, a failed read and a failed tool of a server.
fn a_turn(f: &Fixture) -> Vec<Value> {
    vec![
        f.prompt("u-prompt", 1, "P1", &format!("do {CANARY}")),
        f.attachment(
            "u-rules",
            2,
            json!({ "type": "instructions", "files": [
                { "path": format!("{}/CLAUDE.md", f.repo), "type": "Project", "content": CANARY }
            ]}),
        ),
        f.attachment(
            "u-memory",
            2,
            json!({ "type": "cowork_memory_context", "content": CANARY }),
        ),
        f.attachment(
            "u-tools",
            2,
            json!({ "type": "deferred_tools_record", "entries": [
                { "name": "grep", "description": CANARY, "input_schema": { "title": CANARY } }
            ]}),
        ),
        f.attachment(
            "u-system",
            2,
            json!({ "type": "prompt_snapshot", "systemPrompt": [CANARY, "b"] }),
        ),
        f.attachment(
            "u-model",
            2,
            json!({ "type": "model", "identity": { "modelId": "claude-opus-5-5" }, "text": CANARY }),
        ),
        f.call(3, "t1", "Bash", json!({ "command": "make" })),
        f.result(4, "t1", &format!("Exit code 2\n{CANARY}"), true),
        f.call(5, "t2", "Read", json!({ "file_path": "/x" })),
        f.result(6, "t2", &format!("File does not exist. {CANARY}"), true),
        f.call(7, "t3", "mcp__db__query", json!({ "q": CANARY })),
        f.result(8, "t3", &format!("{CANARY} went wrong"), true),
        f.call(9, "t4", "Grep", json!({ "pattern": "a" })),
        f.result(10, "t4", CANARY, false),
    ]
}

#[test]
fn a_turn_is_recorded_with_its_inputs_and_failures_and_none_of_its_text() {
    let f = Fixture::new();
    f.write("slug/S1.jsonl", &a_turn(&f));
    let out = f.pass();
    assert_eq!((out.error.as_str(), out.skipped_lines), ("", 0), "{out:?}");

    let context = f.rows("session.context");
    let shown: Vec<(&str, String, Vec<InputKind>)> = context
        .iter()
        .map(|row| {
            let set = inputs(row);
            let seen = InputKind::ALL
                .into_iter()
                .filter(|kind| set.get(*kind).is_some())
                .collect();
            let by = detail(row)["shown_by"].as_str().unwrap().to_string();
            (row.object.as_deref().unwrap(), by, seen)
        })
        .collect();
    let expected = [
        (
            "u-prompt",
            "prompt",
            vec![InputKind::Prompt, InputKind::PermissionMode],
        ),
        ("u-rules", "instructions", vec![InputKind::Memory]),
        ("u-memory", "cowork_memory_context", vec![InputKind::Memory]),
        (
            "u-tools",
            "deferred_tools_record",
            vec![InputKind::ToolSchema],
        ),
        ("u-system", "prompt_snapshot", vec![InputKind::SystemPrompt]),
        ("u-model", "model", vec![InputKind::Model]),
    ]
    .map(|(id, by, kinds)| (id, by.to_string(), kinds));
    assert_eq!(shown, expected);
    assert!(context.iter().all(|row| row.outcome == "ok"));
    let prompt = detail(&context[0]);
    assert_eq!(prompt["prompt_id"], "P1");
    assert_eq!(prompt["inputs"]["seen"]["permission_mode"], "acceptEdits");
    assert!(prompt.get("tool").is_none(), "{prompt}");
    assert_eq!(
        inputs(&context[5]).get(InputKind::Model),
        Some("claude-opus-5-5")
    );

    let failed: Vec<[Value; 4]> = f
        .rows("session.tool_error")
        .iter()
        .map(|row| {
            assert_eq!(row.outcome, "failed");
            let detail = detail(row);
            assert!(detail.get("command_meta").is_none(), "{detail}");
            [
                row.object.clone().into(),
                detail["tool"].clone(),
                detail["error_class"].clone(),
                detail["prompt_id"].clone(),
            ]
        })
        .collect();
    assert_eq!(
        json!(failed),
        json!([
            ["t1", "Bash", "command_failed", "P1"],
            ["t2", "Read", "not_found", "P1"],
            ["t3", "mcp__db__query", "other", "P1"],
        ])
    );
    let command = f.rows("session.command");
    assert_eq!(command.len(), 1);
    assert_eq!(detail(&command[0])["prompt_id"], "P1");

    // The bytes on disk, whatever column or table they are in: no text, and no
    // plain hash of the prompt's line that a guess could be tried against.
    let db = ledger::ledger_path(&f.repo);
    let mut wal = db.clone().into_os_string();
    wal.push("-wal");
    let mut stored = std::fs::read(&db).unwrap();
    stored.extend(std::fs::read(&wal).unwrap_or_default());
    let holds = |text: &str| stored.windows(text.len()).any(|w| w == text.as_bytes());
    assert!(holds("acceptEdits"), "the search reads what was stored");
    assert!(!holds(CANARY));
    for line in a_turn(&f) {
        if line["type"] != "assistant" {
            let plain = format!("{:016x}", ledger::ids::fnv1a64(line.to_string().as_bytes()));
            assert!(!holds(&plain), "{line}");
        }
    }
}

#[test]
fn a_line_read_again_is_one_row_even_when_the_key_was_replaced() {
    let f = Fixture::new();
    let path = f.write("slug/S1.jsonl", &a_turn(&f));
    let first = f.pass();
    assert!(first.recorded > 0);
    let before = ledger::tail(&f.repo, 0, 1000).unwrap();

    f.forget(&path);
    let again = f.pass();
    assert_eq!(again.recorded, 0, "{again:?}");

    let key = crate::trace::digest::key_path(std::path::Path::new(&f.repo)).unwrap();
    std::fs::remove_file(&key).unwrap();
    f.forget(&path);
    let rotated = f.pass();
    assert!(key.exists(), "a new key was made");
    assert_eq!(rotated.recorded, 0, "{rotated:?}");
    // A row that had changed would be a collision, which is not a duplicate.
    assert_eq!(rotated.duplicates_refused, first.recorded, "{rotated:?}");
    assert_eq!(ledger::tail(&f.repo, 0, 1000).unwrap().len(), before.len());
}

#[test]
fn one_prompt_in_two_turns_is_two_rows_with_one_digest() {
    let f = Fixture::new();
    f.write(
        "slug/S1.jsonl",
        &[
            f.prompt("u1", 1, "P1", "go on"),
            f.prompt("u2", 2, "P2", "go on"),
            f.prompt("u3", 3, "P3", "stop"),
        ],
    );
    f.pass();
    let rows = f.rows("session.context");
    assert_eq!(rows.len(), 3);
    let same = |a: usize, b: usize| inputs(&rows[a]).same(&inputs(&rows[b]), InputKind::Prompt);
    assert_eq!((same(0, 1), same(0, 2)), (Some(true), Some(false)));
    assert_eq!(detail(&rows[1])["prompt_id"], "P2");
}

#[test]
fn a_subagents_inputs_and_failures_name_it() {
    let f = Fixture::new();
    f.write(
        "slug/S1/subagents/agent-a1.jsonl",
        &[
            f.prompt("u1", 1, "P1", "look"),
            f.call(2, "t1", "Read", json!({})),
            f.result(3, "t1", "File does not exist.", true),
        ],
    );
    f.pass();
    for action in ["session.context", "session.tool_error"] {
        let rows = f.rows(action);
        assert_eq!(rows.len(), 1, "{action}");
        assert_eq!(rows[0].session_id.as_deref(), Some("S1"));
        assert_eq!(detail(&rows[0])["subagent_id"], "a1");
    }
}

#[test]
fn a_subagent_that_died_on_a_rate_limit_is_one_failed_row_however_often_it_is_read() {
    let f = Fixture::new();
    let mut died = f.line(
        "u9",
        3,
        json!({
            "type": "assistant", "isApiErrorMessage": true, "error": "rate_limit",
            "apiErrorStatus": 429,
        }),
    );
    died["message"] = json!({
        "id": "m9", "model": "<synthetic>", "content": [{ "type": "text", "text": CANARY }],
    });
    let path = f.write(
        "slug/S1/subagents/agent-a7.jsonl",
        &[
            f.call(1, "t1", "Bash", json!({ "command": "make" })),
            f.result(2, "t1", "fine", false),
            died,
        ],
    );
    f.pass();
    f.forget(&path);
    assert_eq!(f.pass().recorded, 0);
    let rows = f.rows("session.turn_error");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].outcome, "failed");
    assert_eq!(rows[0].object.as_deref(), Some("u9"));
    assert_eq!(rows[0].session_id.as_deref(), Some("S1"));
    let detail = detail(&rows[0]);
    assert_eq!(detail["error_class"], "rate_limited");
    assert_eq!(detail["subagent_id"], "a7");
    assert!(!detail.to_string().contains(CANARY), "{detail}");
}

#[test]
fn a_failure_read_after_its_call_was_consumed_leaves_its_tool_out() {
    let f = Fixture::new();
    let mut lines = vec![f.call(1, "t1", "Read", json!({}))];
    f.write("slug/S1.jsonl", &lines);
    f.pass();
    lines.push(f.result(2, "t1", "ENOENT: no such file or directory", true));
    f.write("slug/S1.jsonl", &lines);
    f.pass();
    let rows = f.rows("session.tool_error");
    assert_eq!(rows.len(), 1);
    let detail = detail(&rows[0]);
    assert_eq!(detail["error_class"], "not_found");
    assert!(detail.get("tool").is_none(), "{detail}");
}

#[test]
fn a_malformed_attachment_is_counted_and_the_lines_after_it_are_read() {
    let f = Fixture::new();
    f.write(
        "slug/S1.jsonl",
        &[
            f.attachment("a1", 1, json!({ "type": "instructions", "files": 3 })),
            f.attachment(
                "a2",
                1,
                json!({ "type": "deferred_tools_record", "entries": [null] }),
            ),
            f.attachment("a3", 1, json!("instructions")),
            f.prompt("has a space and is no id", 1, "P0", "x"),
            f.prompt("u1", 2, "P1", "go on"),
        ],
    );
    let out = f.pass();
    assert_eq!((out.recorded, out.skipped_lines), (1, 2), "{out:?}");
    assert_eq!(f.rows("session.context")[0].object.as_deref(), Some("u1"));
}

#[test]
fn without_a_key_the_row_is_recorded_and_says_what_is_missing() {
    let f = Fixture::without_git();
    f.write("slug/S1.jsonl", &[f.prompt("u1", 1, "P1", "go on")]);
    let out = f.pass();
    assert_eq!(out.recorded, 1, "{out:?}");
    let set = inputs(&f.rows("session.context")[0]);
    assert_eq!(set.get(InputKind::PermissionMode), Some("acceptEdits"));
    assert!(set.missing().contains(&InputKind::Prompt));
    assert_eq!(set.key_id(), None);
}

/// What the line showed is there, so the value before it must not be taken for the one in force.
#[test]
fn a_row_names_the_inputs_it_could_not_digest_and_only_those() {
    for (f, expected) in [
        (Fixture::without_git(), json!(["prompt"])),
        (Fixture::new(), Value::Null),
    ] {
        f.write("slug/S1.jsonl", &[f.prompt("u1", 1, "P1", "go on")]);
        assert_eq!(f.pass().recorded, 1);
        assert_eq!(detail(&f.rows("session.context")[0])["unread"], expected);
    }
}

#[test]
fn a_transcript_that_shows_no_digested_input_makes_no_key() {
    let f = Fixture::new();
    f.write(
        "slug/S1.jsonl",
        &[
            f.call(1, "t1", "Bash", json!({ "command": "ls" })),
            f.result(2, "t1", "ok", false),
        ],
    );
    assert_eq!(f.pass().recorded, 1);
    let key = crate::trace::digest::key_path(std::path::Path::new(&f.repo)).unwrap();
    assert!(!key.exists());
}
