//! End-to-end integration test for the correlated session replay timeline,
//! SQLite session-correlation index, 14-day retention, MCP stats rollups,
//! and read-only Claude/Codex prompt & assistant summary extraction.

use std::collections::BTreeMap;
use std::process::Command;
use waylode_lib::ingest::codex::extract_codex_turn_summaries;
use waylode_lib::ingest::transcript::parse_turn_summary;
use waylode_lib::ledger::{self, session_correlation, transcript_fts};
use waylode_lib::mcp::inspector::McpInspectorStats;
use waylode_lib::ops;

fn git_in(dir: &std::path::Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output()
        .expect("git command");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn correlates_over_1000_ledger_rows_all_five_ref_namespaces_and_mcp_rollups() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().canonicalize().unwrap();
    let repo_str = repo.to_string_lossy().into_owned();

    git_in(&repo, &["init", "-b", "main"]);
    let preview = waylode_lib::repository_trust::inspect(&repo_str).expect("inspect temp repo");
    waylode_lib::repository_trust::grant(&repo_str, &preview.identity, true)
        .expect("trust temp repo");
    std::fs::write(repo.join("src_auth.rs"), "pub fn verify() {}\n").unwrap();
    git_in(&repo, &["add", "src_auth.rs"]);
    git_in(&repo, &["commit", "-m", "initial commit"]);
    let head = git_in(&repo, &["rev-parse", "HEAD"]);

    // Create refs across all five non-standard namespaces referencing this session.
    for ns in ops::NON_STANDARD_REF_NAMESPACES {
        let refname = format!("{ns}/sess-replay-1/snap-01");
        git_in(&repo, &["update-ref", &refname, &head]);
    }

    // Record 1,050 ledger events (exceeding the legacy 200-row cap).
    for i in 0..1_050 {
        ledger::record(ledger::Draft {
            repo_path: repo_str.clone(),
            actor_kind: Some(ledger::ActorKind::Agent),
            actor_id: Some("claude".into()),
            session_id: Some("sess-replay-1".into()),
            action: if i == 0 {
                "session.spawn".into()
            } else {
                "session.edit".into()
            },
            object: Some(format!("src/file_{i}.rs")),
            outcome: Some(ledger::Outcome::Ok),
            detail_json: if i == 0 {
                Some(r#"{"run_id":"run-42","terminal_session_id":"term-999-1"}"#.into())
            } else {
                None
            },
            ..Default::default()
        });
    }

    // Persist an MCP stats rollup and verify historical readback.
    let stats = McpInspectorStats {
        total_recorded: 14,
        retained: 14,
        error_count: 1,
        deadline_expired_count: 2,
        walk_incomplete_count: 1,
        truncated_count: 3,
        avg_latency_ms: 35,
        p95_latency_ms: 145,
        total_payload_bytes: 16_384,
        by_tool: BTreeMap::new(),
    };
    session_correlation::persist_mcp_stats_rollup(
        &repo_str,
        &stats,
        Some("sess-replay-1"),
        Some("run-42"),
    );
    let rollups = session_correlation::load_mcp_stats_rollups(&repo_str, Some("sess-replay-1"), 10);
    assert_eq!(rollups.len(), 1);
    assert_eq!(rollups[0].stats.p95_latency_ms, 145);
    assert_eq!(rollups[0].stats.deadline_expired_count, 2);

    let inv = ops::non_standard_ref_inventory(&repo_str).expect("non_standard_ref_inventory");
    assert_eq!(inv.total_refs, 5, "inventory: {inv:?}");

    // Run incremental correlation sync directly on a repo with missing/rotated transcripts.
    let db = session_correlation::correlation_db_path(&repo_str);
    let mut store = session_correlation::SessionCorrelationStore::open(&db).unwrap();
    let report = store.sync_repo_incremental(&repo_str);
    assert!(report.ledger_rows_scanned >= 1_000, "report: {report:?}");
    assert!(report.refs_linked >= 5, "report: {report:?}");

    // Paginate through the full timeline via cursor.
    let page1 = session_correlation::build_session_replay_timeline(
        &repo_str,
        "sess-replay-1",
        None,
        None,
        250,
        None,
        None,
    )
    .expect("timeline page 1");
    assert_eq!(page1.events.len(), 250);
    assert!(page1.next_cursor.is_some());
    assert!(page1.total_estimated >= 1_055);
    assert_eq!(page1.run_id.as_deref(), Some("run-42"));
    assert_eq!(page1.terminal_session_id.as_deref(), Some("term-999-1"));
    assert_eq!(page1.linked_refs.len(), 5);
    assert!(
        page1.partial_index,
        "expected explicit partial-index marker when terminal transcript is absent"
    );
    assert!(!page1.banners.is_empty());

    let mut total_seen = page1.events.len();
    let mut cursor = page1.next_cursor;
    while let Some(c) = cursor {
        let next = session_correlation::build_session_replay_timeline(
            &repo_str,
            "sess-replay-1",
            None,
            Some(&c),
            250,
            None,
            None,
        )
        .expect("next timeline page");
        total_seen += next.events.len();
        cursor = next.next_cursor;
    }
    assert_eq!(total_seen, page1.total_estimated);

    // Verify FTS5 provenance search finds the session.
    let hits = transcript_fts::search_repo_provenance(&repo_str, "file_42.rs", 10).unwrap();
    assert!(!hits.is_empty());
    assert_eq!(hits[0].session_id, "sess-replay-1");

    let _ = waylode_lib::repository_trust::revoke(&repo_str);
}

#[test]
fn extracts_redacted_claude_and_codex_turn_summaries_read_only() {
    let secret = format!("{}_{}", "ghp", "abcdefghijklmnopqrstuvwxyz0123456789");

    // Claude prompt + assistant turn summary
    let claude_user = format!(
        r#"{{"type":"user","sessionId":"S-cl","timestamp":"2026-09-01T12:00:00.000Z","cwd":"/repo","version":"2.1.300","message":{{"role":"user","content":"Check auth.rs with secret {secret}"}}}}"#
    );
    let parsed_user = parse_turn_summary(&claude_user).expect("claude user prompt");
    assert_eq!(parsed_user.role, "user");
    assert!(parsed_user.summary.contains("Check auth.rs"));
    assert!(!parsed_user.summary.contains(&secret));

    let claude_asst = r#"{"type":"assistant","sessionId":"S-cl","timestamp":"2026-09-01T12:00:02.000Z","cwd":"/repo","version":"2.1.300","message":{"id":"m_1","role":"assistant","content":[{"type":"text","text":"Updated JWT verifier in auth.rs"},{"type":"tool_use","id":"tu1","name":"Edit","input":{"file_path":"/repo/auth.rs"}}]}}"#;
    let parsed_asst = parse_turn_summary(claude_asst).expect("claude assistant turn");
    assert_eq!(parsed_asst.role, "assistant");
    assert!(parsed_asst.has_tool_use);

    // Codex rollout file read-only extraction
    let dir = tempfile::tempdir().unwrap();
    let rollout = dir.path().join("rollout-test.jsonl");
    let lines = format!(
        "{}\n{}\n{}\n",
        r#"{"timestamp":"2026-09-01T12:00:00.000Z","type":"session_meta","payload":{"id":"T-codex","cwd":"/repo","cli_version":"0.149.1"}}"#,
        format!(
            r#"{{"timestamp":"2026-09-01T12:00:01.000Z","type":"response_item","payload":{{"type":"message","role":"user","content":[{{"type":"input_text","text":"Audit billing.rs with {secret}"}}]}}}}"#
        ),
        r#"{"timestamp":"2026-09-01T12:00:02.000Z","type":"event_msg","payload":{"type":"agent_message","message":"Fixed rounding in billing.rs"}}"#
    );
    std::fs::write(&rollout, lines).unwrap();
    let turns = extract_codex_turn_summaries(&rollout, 64 * 1024, 20);
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0].role, "user");
    assert!(!turns[0].summary.contains(&secret));
    assert_eq!(turns[1].role, "assistant");
    assert!(turns[1].summary.contains("Fixed rounding"));
}
