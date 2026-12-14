//! Transcript sources: what moving Claude behind the source trait must leave
//! byte-identical, and what the Codex source must record.

use super::*;

fn with_roots<T>(claude: &std::path::Path, f: impl FnOnce() -> T) -> T {
    let serial = crate::test_support::env::env_serial();
    let _env = crate::test_support::env::bind_env(&serial).set("GITPULSE_TRANSCRIPT_ROOT", claude);
    f()
}

fn claude_line(
    cwd: &str,
    session: &str,
    second: u32,
    tool: &str,
    input: serde_json::Value,
) -> String {
    serde_json::json!({
        "type": "assistant",
        "sessionId": session,
        "timestamp": format!("2026-09-01T12:00:{second:02}.000Z"),
        "version": "2.1.241",
        "cwd": cwd,
        "gitBranch": "main",
        "message": { "content": [
            { "type": "text", "text": "working" },
            { "type": "tool_use", "name": tool, "input": input }
        ]}
    })
    .to_string()
}

/// FNV-1a over `text`: a digest that does not move with the toolchain.
fn fnv1a(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Every row a Claude corpus produces, as one canonical text: each field the
/// ledger keeps except the ids and the ingest-time stamp, with the repository's
/// own path made constant, in sorted order.
fn claude_rows_digest() -> (String, u64) {
    let repo_dir = tempfile::tempdir().unwrap();
    // Spelled with `/`, so the path reads the same through `{:?}` and JSON,
    // which double a backslash, and the `<repo>` replacement finds it.
    let repo = crate::test_support::canonical_slash_path(repo_dir.path()).unwrap();
    let repo = repo.to_str().unwrap();
    let corpus = tempfile::tempdir().unwrap();
    let slug = corpus.path().join("slug");
    std::fs::create_dir_all(&slug).unwrap();
    let body = [
        claude_line(
            repo,
            "S1",
            1,
            "Edit",
            serde_json::json!({ "file_path": format!("{repo}/src/a.rs") }),
        ),
        claude_line(
            repo,
            "S1",
            2,
            "Bash",
            serde_json::json!({ "command": "cargo test" }),
        ),
        claude_line(
            repo,
            "S1",
            3,
            "Read",
            serde_json::json!({ "file_path": format!("{repo}/src/a.rs") }),
        ),
        claude_line(
            "/elsewhere",
            "S1",
            4,
            "Bash",
            serde_json::json!({ "command": "ls" }),
        ),
        "{\"type\":\"assistant\", this is not json}".to_string(),
        claude_line(
            repo,
            "S1",
            5,
            "Write",
            serde_json::json!({ "file_path": format!("{repo}/src/b.rs") }),
        ),
    ]
    .join("\n");
    std::fs::write(slug.join("S1.jsonl"), body + "\n").unwrap();
    std::fs::write(
        slug.join("S2.jsonl"),
        claude_line(
            repo,
            "S2",
            9,
            "NotebookEdit",
            serde_json::json!({ "file_path": format!("{repo}/n.ipynb") }),
        ) + "\n",
    )
    .unwrap();

    let out = with_roots(corpus.path(), || ingest_transcripts(repo));
    let mut rows: Vec<String> = ledger::tail(repo, 0, 100)
        .unwrap()
        .iter()
        .map(|e| {
            // The row identity names the transcript by a digest of its path,
            // which is a temporary directory here. Everything else in the
            // detail stays pinned byte for byte.
            let detail = e.detail_json.as_deref().map(|detail| {
                let start = detail
                    .find(&format!(",\"{}\":\"", ledger::TRANSCRIPT_ROW_KEY))
                    .expect("a transcript row names its line");
                let end = start + detail[start + 1..].find("\",").unwrap() + 2;
                format!("{}{}", &detail[..start], &detail[end..])
            });
            format!(
                "{}|{:?}|{:?}|{}|{:?}|{}|{:?}|{:?}|{:?}",
                e.action,
                e.object,
                e.session_id,
                e.actor_kind,
                e.actor_id,
                e.outcome,
                e.worktree_path,
                e.task_id,
                detail
            )
            .replace(repo, "<repo>")
        })
        .collect();
    rows.sort();
    let canonical = format!(
        "recorded={} transcripts={} skipped={} listed={} complete={:?} error={:?}\n{}",
        out.recorded,
        out.transcripts,
        out.skipped_lines,
        out.transcripts_listed,
        out.walk_complete,
        out.error,
        rows.join("\n")
    );
    let digest = fnv1a(&canonical);
    (canonical, digest)
}

/// Pinned on the code before the source trait existed: the trait is a
/// refactor of the Claude path, so every row and every counter it produces
/// must be the one the old code produced. Moved twice, deliberately, for the
/// command record a Bash row now carries in `detail_json` (`command_meta`,
/// `cwd`, `background`, `cwd_trusted`: additive keys, no column or schema
/// change). The fixture's call has no message id, so its `cwd_trusted` is
/// false: only the first Bash call of an identified message is trusted.
const CLAUDE_DIGEST: u64 = 10_997_412_588_441_155_206;

#[test]
fn claude_rows_are_byte_identical_to_what_they_were_before_sources() {
    let (canonical, digest) = claude_rows_digest();
    assert_eq!(
        digest, CLAUDE_DIGEST,
        "digest moved; rows were:\n{canonical}"
    );
}

#[test]
fn waylode_transcript_root_takes_precedence_over_legacy_when_non_empty() {
    use crate::ingest::source::{ClaudeSource, SourceRoot, TranscriptSource};
    let dir = tempfile::tempdir().unwrap();
    let new_root = dir.path().join("waylode-transcripts");
    let old_root = dir.path().join("gitpulse-transcripts");
    let serial = crate::test_support::env::env_serial();

    {
        let _env = crate::test_support::env::bind_env(&serial)
            .set("WAYLODE_TRANSCRIPT_ROOT", &new_root)
            .set("GITPULSE_TRANSCRIPT_ROOT", &old_root);
        let roots = ClaudeSource.roots();
        assert_eq!(
            roots.list,
            vec![SourceRoot {
                path: new_root.clone(),
                explicit: true
            }]
        );
    }

    {
        let _env = crate::test_support::env::bind_env(&serial)
            .set("WAYLODE_TRANSCRIPT_ROOT", "")
            .set("GITPULSE_TRANSCRIPT_ROOT", &old_root);
        let roots = ClaudeSource.roots();
        assert_eq!(
            roots.list,
            vec![SourceRoot {
                path: old_root,
                explicit: true
            }]
        );
    }
}

#[test]
fn sources_discovers_and_ingests_cursor_and_antigravity_without_duplicates_or_prose() {
    let repo_dir = tempfile::tempdir().unwrap();
    let repo = crate::test_support::canonical_slash_path(repo_dir.path()).unwrap();
    let repo_str = repo.to_str().unwrap();

    let empty_claude = tempfile::tempdir().unwrap();
    let empty_codex = tempfile::tempdir().unwrap();
    let cursor_root = tempfile::tempdir().unwrap();
    let agy_root = tempfile::tempdir().unwrap();

    let secret_prompt = "TOP_SECRET_USER_PROMPT_NEVER_STORE";
    let secret_prose = "TOP_SECRET_ASSISTANT_PROSE_NEVER_STORE";
    let secret_reasoning = "TOP_SECRET_REASONING_TRACE_NEVER_STORE";

    // Write a Cursor JSONL transcript with edit, shell command, paired results, and prose.
    let cursor_file = cursor_root
        .path()
        .join("agent-transcripts")
        .join("cur-1.jsonl");
    std::fs::create_dir_all(cursor_file.parent().unwrap()).unwrap();
    let cursor_lines = vec![
        serde_json::json!({
            "type": "session_meta",
            "session_id": "CUR-S1",
            "cwd": repo_str,
            "timestamp": "2026-09-01T12:00:00.000Z"
        })
        .to_string(),
        serde_json::json!({
            "type": "user",
            "content": secret_prompt,
            "timestamp": "2026-09-01T12:00:01.000Z"
        })
        .to_string(),
        serde_json::json!({
            "type": "assistant",
            "session_id": "CUR-S1",
            "cwd": repo_str,
            "timestamp": "2026-09-01T12:00:02.000Z",
            "message": {
                "content": [
                    { "type": "thinking", "thinking": secret_reasoning },
                    { "type": "text", "text": secret_prose },
                    { "type": "tool_use", "id": "cur_t1", "name": "edit_file", "input": { "target_file": format!("{repo_str}/src/cursor_edit.rs") } },
                    { "type": "tool_use", "id": "cur_t2", "name": "run_terminal_cmd", "input": { "command": "cargo test --lib" } }
                ]
            }
        })
        .to_string(),
        serde_json::json!({
            "type": "tool_result",
            "tool_use_id": "cur_t1",
            "is_error": false,
            "timestamp": "2026-09-01T12:00:03.000Z"
        })
        .to_string(),
        serde_json::json!({
            "type": "tool_result",
            "tool_use_id": "cur_t2",
            "exit_code": 0,
            "timestamp": "2026-09-01T12:00:05.000Z"
        })
        .to_string(),
    ];
    std::fs::write(&cursor_file, cursor_lines.join("\n") + "\n").unwrap();

    // Write an Antigravity JSONL transcript with edit, shell command, paired results, and prose.
    let agy_file = agy_root.path().join("conversations").join("agy-1.jsonl");
    std::fs::create_dir_all(agy_file.parent().unwrap()).unwrap();
    let agy_lines = vec![
        serde_json::json!({
            "type": "session_meta",
            "conversation_id": "AGY-S1",
            "cwd": repo_str,
            "timestamp": "2026-09-01T12:01:00.000Z"
        })
        .to_string(),
        serde_json::json!({
            "type": "user",
            "text": secret_prompt,
            "timestamp": "2026-09-01T12:01:01.000Z"
        })
        .to_string(),
        serde_json::json!({
            "type": "tool_call",
            "conversation_id": "AGY-S1",
            "cwd": repo_str,
            "id": "agy_t1",
            "name": "replace_file_content",
            "arguments": { "TargetFile": format!("{repo_str}/src/agy_edit.rs") },
            "timestamp": "2026-09-01T12:01:02.000Z"
        })
        .to_string(),
        serde_json::json!({
            "type": "tool_result",
            "call_id": "agy_t1",
            "is_error": false,
            "timestamp": "2026-09-01T12:01:03.000Z"
        })
        .to_string(),
        serde_json::json!({
            "type": "tool_call",
            "conversation_id": "AGY-S1",
            "cwd": repo_str,
            "id": "agy_t2",
            "name": "run_command",
            "arguments": { "CommandLine": "git status", "Cwd": repo_str },
            "timestamp": "2026-09-01T12:01:04.000Z"
        })
        .to_string(),
        serde_json::json!({
            "type": "tool_result",
            "call_id": "agy_t2",
            "exit_code": 0,
            "timestamp": "2026-09-01T12:01:06.000Z"
        })
        .to_string(),
    ];
    std::fs::write(&agy_file, agy_lines.join("\n") + "\n").unwrap();

    let run_pass = || {
        let serial = crate::test_support::env::env_serial();
        let _env = crate::test_support::env::bind_env(&serial)
            .set("WAYLODE_TRANSCRIPT_ROOT", empty_claude.path())
            .set("WAYLODE_CODEX_TRANSCRIPT_ROOT", empty_codex.path())
            .set("WAYLODE_CURSOR_TRANSCRIPT_ROOT", cursor_root.path())
            .set("WAYLODE_ANTIGRAVITY_TRANSCRIPT_ROOT", agy_root.path());
        ingest_transcripts(repo_str)
    };

    // Pass 1: records 2 Cursor rows + 2 Antigravity rows.
    let pass1 = run_pass();
    assert_eq!(pass1.recorded, 4, "{pass1:?}");

    // Pass 2 (no changes): records 0 rows (no duplicates).
    let pass2 = run_pass();
    assert_eq!(
        pass2.recorded, 0,
        "resumed pass must not duplicate: {pass2:?}"
    );

    // Append one more paired call to Cursor and run Pass 3 -> records exactly 1 row.
    {
        let mut f = std::fs::File::options()
            .append(true)
            .open(&cursor_file)
            .unwrap();
        let more = [
            serde_json::json!({
                "type": "tool_call",
                "id": "cur_t3",
                "name": "write_to_file",
                "arguments": { "file_path": format!("{repo_str}/src/cursor_new.rs") },
                "timestamp": "2026-09-01T12:02:00.000Z"
            })
            .to_string(),
            serde_json::json!({
                "type": "tool_result",
                "tool_use_id": "cur_t3",
                "is_error": false,
                "timestamp": "2026-09-01T12:02:01.000Z"
            })
            .to_string(),
        ];
        std::io::Write::write_all(&mut f, (more.join("\n") + "\n").as_bytes()).unwrap();
    }
    let pass3 = run_pass();
    assert_eq!(
        pass3.recorded, 1,
        "appended Cursor call must record once: {pass3:?}"
    );

    let all_rows = ledger::tail(repo_str, 0, 100).unwrap();
    let cursor_rows: Vec<_> = all_rows
        .iter()
        .filter(|r| r.actor_id.as_deref() == Some("cursor"))
        .collect();
    let agy_rows: Vec<_> = all_rows
        .iter()
        .filter(|r| r.actor_id.as_deref() == Some("antigravity"))
        .collect();
    assert_eq!(cursor_rows.len(), 3, "{cursor_rows:?}");
    assert_eq!(agy_rows.len(), 2, "{agy_rows:?}");
    assert!(cursor_rows.iter().any(|r| r.action == "session.edit"));
    assert!(cursor_rows.iter().any(|r| r.action == "session.command"));
    assert!(agy_rows.iter().any(|r| r.action == "session.edit"));
    assert!(agy_rows.iter().any(|r| r.action == "session.command"));

    // Verify no prompts, reasoning traces, or assistant prose leaked into the ledger.
    for row in &all_rows {
        let blob = format!("{:?} {:?}", row.object, row.detail_json);
        assert!(!blob.contains(secret_prompt), "prompt leaked: {blob}");
        assert!(!blob.contains(secret_prose), "prose leaked: {blob}");
        assert!(!blob.contains(secret_reasoning), "reasoning leaked: {blob}");
    }
}
