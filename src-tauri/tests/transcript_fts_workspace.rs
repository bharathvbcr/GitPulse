//! End-to-end integration tests for the workspace-wide WAL SQLite FTS5
//! provenance index, bounded background incremental indexer, paginated ledger
//! draining past 1000 rows, settled terminal transcript tails, turn-checkpoint
//! touched file paths, and read-only cross-repository search.

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use std::path::Path;
use std::process::Command;
use std::time::Duration;
use waylode_lib::engine::turn_checkpoint::{
    capture_turn_checkpoint, list_turn_checkpoints, CaptureConfig, CaptureRequest, TurnEvent,
};
use waylode_lib::ledger;
use waylode_lib::ledger::transcript_fts::{
    build_fts5_match_query, resolve_repo_anchor, search_workspace_readonly, ProvenanceDoc,
    TranscriptFtsStore, WorkspaceFtsIndexer, DEFAULT_RETENTION_SECS,
};
use waylode_lib::terminal::TranscriptTail;

fn git_ok(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

fn init_git_repo(dir: &Path) -> String {
    std::fs::create_dir_all(dir).unwrap();
    let canon = dir.canonicalize().unwrap();
    git_ok(&canon, &["init", "-b", "main"]);
    git_ok(&canon, &["config", "user.email", "test@waylode.local"]);
    git_ok(&canon, &["config", "user.name", "Waylode Test"]);
    std::fs::write(canon.join("README.md"), "# test\n").unwrap();
    git_ok(&canon, &["add", "README.md"]);
    git_ok(&canon, &["commit", "-m", "initial commit"]);
    let path = canon.to_string_lossy().into_owned();
    let preview = waylode_lib::repository_trust::inspect(&path).expect("inspect fixture");
    waylode_lib::repository_trust::grant(&path, &preview.identity, false)
        .expect("grant session trust");
    path
}

#[test]
fn query_builder_supports_and_default_phrases_or_and_structured_prefixes() {
    assert_eq!(
        build_fts5_match_query("auth.rs retry").as_deref(),
        Some("\"auth.rs\" AND \"retry\"")
    );
    assert_eq!(
        build_fts5_match_query("file:auth.rs \"retry loop\"").as_deref(),
        Some("file_path:\"auth.rs\" AND \"retry loop\"")
    );
    assert_eq!(
        build_fts5_match_query("migration OR rollback").as_deref(),
        Some("\"migration\" OR \"rollback\"")
    );
    assert_eq!(
        build_fts5_match_query("session:sess-99 kind:turn_checkpoint").as_deref(),
        Some("session_id:\"sess-99\" AND source_kind:\"turn_checkpoint\"")
    );
    assert_eq!(build_fts5_match_query("   "), None);
}

#[test]
fn workspace_store_ranks_across_repos_emits_double_bracket_snippets_and_scrubs_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("workspace_fts.sqlite");
    let mut store = TranscriptFtsStore::open(&db_path).expect("open workspace FTS5");

    let ghp = format!("{}_{}", "ghp", "abcdefghijklmnopqrstuvwxyz0123456789");
    store
        .index_docs(&[
            ProvenanceDoc {
                doc_id: "a-1".into(),
                repo_anchor: "/ws/repo-alpha".into(),
                source_kind: "transcript".into(),
                session_id: "sess-alpha".into(),
                file_path: Some("src/auth.rs".into()),
                touched_files: vec![],
                timestamp: "2026-12-01T10:00:00Z".into(),
                body: format!("Added exponential backoff retry loop in src/auth.rs token={ghp}"),
            },
            ProvenanceDoc {
                doc_id: "b-1".into(),
                repo_anchor: "/ws/repo-beta".into(),
                source_kind: "ledger".into(),
                session_id: "sess-beta".into(),
                file_path: Some("src/db.rs".into()),
                touched_files: vec![],
                timestamp: "2026-12-01T10:05:00Z".into(),
                body: "Migration failure inside retry loop".into(),
            },
            ProvenanceDoc {
                doc_id: "a-2".into(),
                repo_anchor: "/ws/repo-alpha".into(),
                source_kind: "transcript".into(),
                session_id: "sess-other".into(),
                file_path: Some("src/auth.rs".into()),
                touched_files: vec![],
                timestamp: "2026-12-01T10:06:00Z".into(),
                body: "Changed salt length without retry".into(),
            },
        ])
        .unwrap();

    // Cross-repo unified BM25 search
    let cross = search_workspace_readonly(&db_path, "\"retry loop\"", None, None, 20, false)
        .expect("readonly cross-repo search");
    assert_eq!(cross.hits.len(), 2);
    assert_eq!(cross.indexed_repos.len(), 2);
    assert_eq!(cross.total_docs, 3);
    assert!(cross.hits.iter().all(|h| !h.body_excerpt.contains(&ghp)));
    assert!(
        cross.hits.iter().any(|h| h.snippet.contains("[[retry")),
        "expected [[...]] snippet delimiters in {:?}",
        cross.hits
    );

    // Structured field + phrase with default AND excludes a-2 and b-1
    let precise = search_workspace_readonly(
        &db_path,
        "file:auth.rs \"retry loop\"",
        None,
        None,
        20,
        false,
    )
    .unwrap();
    assert_eq!(precise.hits.len(), 1);
    assert_eq!(precise.hits[0].doc_id, "a-1");

    // Repo anchor & source kind filtering
    let only_beta = search_workspace_readonly(
        &db_path,
        "\"retry loop\"",
        Some("/ws/repo-beta"),
        Some("ledger"),
        20,
        false,
    )
    .unwrap();
    assert_eq!(only_beta.hits.len(), 1);
    assert_eq!(only_beta.hits[0].repo_anchor, "/ws/repo-beta");
}

#[test]
fn paginates_ledger_beyond_1000_rows_classifies_exact_actions_and_indexes_checkpoints() {
    let dir = tempfile::tempdir().unwrap();
    let repo_dir = dir.path().join("repo-one");
    let repo_str = init_git_repo(&repo_dir);

    // Create a file change and capture a real turn checkpoint so touched_files is populated.
    std::fs::create_dir_all(repo_dir.join("src")).unwrap();
    std::fs::write(
        repo_dir.join("src/auth.rs"),
        "pub fn verify() -> bool { true }\n",
    )
    .unwrap();
    std::fs::write(repo_dir.join("src/retry.rs"), "pub fn backoff() {}\n").unwrap();
    let cap = capture_turn_checkpoint(
        &repo_str,
        &CaptureRequest {
            event: TurnEvent::TurnEnd,
            session_id: Some("sess-cp-1"),
            label: Some("Implement auth retry"),
        },
        &CaptureConfig::production(),
    );
    assert_eq!(cap.outcome.as_str(), "captured");

    let listed = list_turn_checkpoints(&repo_str, 10).expect("list turn checkpoints");
    assert_eq!(listed.entries.len(), 1);
    assert!(
        listed.entries[0]
            .touched_files
            .iter()
            .any(|p| p == "src/auth.rs"),
        "expected src/auth.rs in touched_files: {:?}",
        listed.entries[0].touched_files
    );

    // Insert 1,050 ledger rows to prove pagination drains past 1000 rows.
    for i in 0..1048 {
        ledger::record(ledger::Draft {
            repo_path: repo_str.clone(),
            actor_kind: Some(ledger::ActorKind::Agent),
            actor_id: Some("claude".into()),
            session_id: Some("sess-bulk".into()),
            action: "file.edit".into(),
            object: Some(format!("src/mod_{i}.rs")),
            outcome: Some(ledger::Outcome::Ok),
            detail_json: Some(format!("{{\"seq\":{i}}}")),
            ..Default::default()
        });
    }
    // `session.spawn` is NOT in `ingest::transcript::ACTIONS` -> must remain `"ledger"`.
    ledger::record(ledger::Draft {
        repo_path: repo_str.clone(),
        actor_kind: Some(ledger::ActorKind::Human),
        session_id: Some("sess-spawn".into()),
        action: "session.spawn".into(),
        outcome: Some(ledger::Outcome::Ok),
        detail_json: Some("{\"marker\":\"spawn_stays_ledger\"}".into()),
        ..Default::default()
    });
    // `session.edit` IS in `ingest::transcript::ACTIONS` -> must be `"transcript"`.
    ledger::record(ledger::Draft {
        repo_path: repo_str.clone(),
        actor_kind: Some(ledger::ActorKind::Agent),
        actor_id: Some("claude".into()),
        session_id: Some("sess-1050".into()),
        action: "session.edit".into(),
        object: Some("src/auth.rs".into()),
        outcome: Some(ledger::Outcome::Ok),
        detail_json: Some("{\"reason\":\"beyond_1000_marker\"}".into()),
        ..Default::default()
    });

    let db_path = dir.path().join("workspace.sqlite");
    let mut store = TranscriptFtsStore::open(&db_path).unwrap();
    let indexed = store.sync_repo_sources(&repo_str).unwrap();
    assert!(
        indexed >= 1051,
        "expected >= 1051 indexed docs, got {indexed}"
    );

    // Row beyond 1000 is indexed and classified as `"transcript"`.
    let beyond = store.search("beyond_1000_marker", 5).unwrap();
    assert_eq!(beyond.len(), 1);
    assert_eq!(beyond[0].source_kind, "transcript");
    assert_eq!(beyond[0].repo_anchor, resolve_repo_anchor(&repo_str));

    // `session.spawn` is classified as `"ledger"`.
    let spawn = store.search("spawn_stays_ledger", 5).unwrap();
    assert_eq!(spawn.len(), 1);
    assert_eq!(spawn[0].source_kind, "ledger");

    // Turn checkpoint stores full touched file paths (not `cp.ref_name`).
    let cp_hits = store
        .search("kind:turn_checkpoint file:src/retry.rs", 5)
        .unwrap();
    assert_eq!(cp_hits.len(), 1);
    assert_ne!(
        cp_hits[0].file_path.as_deref(),
        Some(listed.entries[0].ref_name.as_str())
    );
    assert!(cp_hits[0]
        .touched_files
        .contains(&"src/auth.rs".to_string()));
    assert!(cp_hits[0]
        .touched_files
        .contains(&"src/retry.rs".to_string()));
}

#[test]
fn background_worker_indexes_settled_terminal_tails_and_prunes_deleted_repos() {
    let dir = tempfile::tempdir().unwrap();
    let repo_dir = dir.path().join("repo-bg");
    let repo_str = init_git_repo(&repo_dir);
    let db_path = dir.path().join("bg_workspace.sqlite");

    let indexer = WorkspaceFtsIndexer::start(db_path.clone());
    // Read-only search before DB exists returns immediately without creating DB.
    let empty = indexer
        .search_readonly("migration_0042", None, None, 10)
        .unwrap();
    assert!(empty.hits.is_empty());

    let raw_term = "\x1b[31mERROR\x1b[0m migration_0042 failed on table users\r\n";
    indexer.notify_terminal_tail(
        &repo_str,
        "term-42",
        TranscriptTail {
            data_b64: BASE64.encode(raw_term),
            bytes: raw_term.len(),
            retained: raw_term.len() as u64,
            total_bytes: raw_term.len() as u64,
            truncated: false,
            rotated: false,
            clipped: false,
            gap_markers: 0,
            unrecorded_bytes: 0,
            redacted: true,
            live: false,
            settled: true,
            recording_error: None,
            run_id: None,
        },
    );

    let mut found = None;
    for _ in 0..40 {
        let res = indexer
            .search_readonly("migration_0042", None, Some("terminal_transcript"), 10)
            .unwrap();
        if !res.hits.is_empty() {
            found = Some(res);
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    indexer.shutdown();

    let res = found.expect("background worker should index settled terminal transcript");
    assert_eq!(res.hits.len(), 1);
    assert_eq!(res.hits[0].session_id, "term-42");
    assert!(!res.hits[0].body_excerpt.contains("\x1b["));

    // Delete repo directory and confirm retention pruning removes its records cleanly.
    std::fs::remove_dir_all(&repo_dir).unwrap();
    let mut store = TranscriptFtsStore::open(&db_path).unwrap();
    let pruned = store.prune_retention(DEFAULT_RETENTION_SECS, 1000).unwrap();
    assert!(pruned >= 1);
    assert!(store.search("migration_0042", 5).unwrap().is_empty());
}
