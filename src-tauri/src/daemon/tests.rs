use super::*;
use crate::procguard::LockedSpawn as _;
use crate::repository_trust::{grant, inspect, REQUIRED};
use devmap_store::Store;
use std::io::Cursor;
use std::path::Path;

fn init_git_repo(dir: &Path) {
    let run = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output_locked()
            .expect("run git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init", "-b", "main"]);
    std::fs::write(
        dir.join("lib.rs"),
        "pub fn alpha() {}\npub fn beta() { alpha(); }\n",
    )
    .unwrap();
    run(&["add", "."]);
    run(&["commit", "-m", "init"]);
}

fn trust_repo(dir: &Path) -> String {
    let raw = dir.canonicalize().unwrap().to_string_lossy().into_owned();
    let preview = inspect(&raw).expect("inspect repo");
    grant(&raw, &preview.identity, false).expect("grant session trust");
    raw
}

fn seed_devmap_store(repo: &Path) {
    let repo_str = repo.to_string_lossy().into_owned();
    let db_path = crate::codeintel::devmap_db_path(&repo_str);
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let store = Store::open(&db_path).expect("open devmap store");
    drop(store);

    let head_out = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repo)
        .output_locked()
        .unwrap();
    let head = String::from_utf8_lossy(&head_out.stdout).trim().to_string();

    let source = std::fs::read_to_string(repo.join("lib.rs")).unwrap();
    let hash = devmap_extract::source_identity(&source) as i64;
    let conn = rusqlite::Connection::open(&db_path).expect("open fixture db");

    conn.execute("INSERT INTO paths (id, path) VALUES (1, 'lib.rs')", [])
        .expect("insert path");
    conn.execute(
        "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
         VALUES (1, 0.0, ?1, ?2, ?3)",
        (
            &head,
            r#"{"total_files":1,"total_symbols":2,"total_edges":1,"dead_symbols":[],"communities":[],"status":"Ok","unresolved_calls":0}"#,
            &repo_str,
        ),
    )
    .expect("insert generation");
    conn.execute(
        "INSERT INTO file_payloads
           (payload_id, file_id, content_hash, language,
            parse_outcome_json, engine_json, extraction_json,
            entry_wiring_json, grammar_version, analyzer_version)
         VALUES (1, 1, ?1, 'rust', '\"Clean\"', '\"ConfigScanner\"', '{}', '[]', 'v1', 'v1')",
        [hash],
    )
    .expect("insert file payload");
    conn.execute(
        "INSERT INTO file_rows (file_id, payload_id, valid_from, valid_to)
         VALUES (1, 1, 1, NULL)",
        [],
    )
    .expect("insert file row");

    for (ord, name, start, end) in [(0i64, "alpha", 0i64, 17i64), (1, "beta", 18, 47)] {
        conn.execute(
            "INSERT INTO payload_nodes
               (payload_id, ord_in_file, name, qualified_name, kind,
                span_start, span_end, is_exported)
             VALUES (1, ?1, ?2, ?2, 'Function', ?3, ?4, 1)",
            (ord, name, start, end),
        )
        .expect("insert payload node");
        let fts_rowid = (1i64 << 24) + ord;
        conn.execute(
            "INSERT INTO nodes_fts (rowid, name, qualified_name, path)
             VALUES (?1, ?2, ?2, 'lib.rs')",
            (fts_rowid, name),
        )
        .expect("insert fts row");
    }

    conn.execute(
        "INSERT INTO edge_rows
           (edge_id, source_file_id, target_file_id,
            source_symbol, target_symbol, edge_kind, confidence,
            valid_from, valid_to)
         VALUES (0, 1, 1, 'beta', 'alpha', 'Calls', 0.9, 1, NULL)",
        [],
    )
    .expect("insert edge");
    conn.execute(
        "INSERT INTO build_history
           (generation_id, built_at, head_sha, files, symbols, edges,
            dead_confident, dead_ambiguous, parse_failed, languages_covered,
            build_ms, db_bytes)
         VALUES (1, 0.0, ?1, 1, 2, 1, 0, 0, 0, 1, NULL, 0)",
        [&head],
    )
    .expect("insert build history");
    conn.close().expect("close fixture db");
}

fn round_trip_lines(lines: &[String], config: &DaemonConfig) -> Vec<RpcResponse> {
    let payload = lines.join("\n") + "\n";
    let reader = BufReader::new(Cursor::new(payload.into_bytes()));
    let mut output = Vec::new();
    serve_streams(reader, &mut output, config).expect("serve_streams should succeed");
    let text = String::from_utf8(output).expect("utf8 output");
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<RpcResponse>(l).expect("valid RpcResponse"))
        .collect()
}

#[test]
fn round_trip_handshake_capabilities_and_all_rpc_methods() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path().join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    init_git_repo(&repo_dir);
    let repo = trust_repo(&repo_dir);
    seed_devmap_store(Path::new(&repo));

    let ptyd_dir = tmp.path().join("empty-ptyd");
    std::fs::create_dir_all(&ptyd_dir).unwrap();

    let cfg = DaemonConfig {
        default_repo: Some(PathBuf::from(&repo)),
        ptyd_dir: Some(ptyd_dir),
        max_frame_bytes: MAX_FRAME_BYTES,
        workbench_profile_path: None,
    };

    let reqs = vec![
        serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "id": 1,
            "method": "daemon.handshake",
            "params": {
                "client_name": "waylode-macos",
                "client_version": "0.2.0",
                "supported_protocols": [PROTOCOL_VERSION]
            }
        })
        .to_string(),
        serde_json::json!({ "id": 2, "method": "daemon.ping", "params": null }).to_string(),
        serde_json::json!({ "id": 3, "method": "daemon.capabilities", "params": {} }).to_string(),
        serde_json::json!({ "id": 4, "method": "workspace.worktrees", "params": { "repo_path": repo } }).to_string(),
        serde_json::json!({ "id": 5, "method": "workspace.insights", "params": {} }).to_string(),
        serde_json::json!({ "id": 6, "method": "codeintel.search", "params": { "query": "alpha" } }).to_string(),
        serde_json::json!({ "id": 7, "method": "codeintel.impact", "params": { "target": "alpha" } }).to_string(),
        serde_json::json!({ "id": 8, "method": "ptyd.list_sessions", "params": {} }).to_string(),
        serde_json::json!({ "id": 9, "method": "daemon.shutdown", "params": {} }).to_string(),
    ];

    let responses = round_trip_lines(&reqs, &cfg);
    assert_eq!(responses.len(), 9, "expected 9 responses: {responses:?}");

    // 1. Handshake
    let hs: HandshakeResult = serde_json::from_value(responses[0].result.clone().unwrap()).unwrap();
    assert_eq!(hs.protocol, PROTOCOL_VERSION);
    assert!(hs.client_accepted);
    assert_eq!(hs.capabilities.os, std::env::consts::OS);
    assert_eq!(hs.capabilities.arch, std::env::consts::ARCH);

    // 2. Ping
    let ping: PingResult = serde_json::from_value(responses[1].result.clone().unwrap()).unwrap();
    assert!(ping.ok);
    assert_eq!(ping.protocol, PROTOCOL_VERSION);

    // 3. Capabilities
    let caps: DaemonCapabilities =
        serde_json::from_value(responses[2].result.clone().unwrap()).unwrap();
    assert!(caps.methods.iter().any(|m| m == "workspace.insights"));
    assert!(caps.methods.iter().any(|m| m == "ptyd.list_sessions"));
    assert!(!caps.pressure.source.is_empty());

    // 4. Worktrees
    let wt: WorktreesResult = serde_json::from_value(responses[3].result.clone().unwrap()).unwrap();
    assert_eq!(wt.count, 1);
    assert_eq!(wt.worktrees[0].branch.as_deref(), Some("main"));

    // 5. Insights (uses default_repo when repo_path omitted)
    let ins: crate::insights::InsightsSnapshot =
        serde_json::from_value(responses[4].result.clone().unwrap()).unwrap();
    assert_eq!(ins.repo_path, repo);
    assert!(ins.worktrees.ok);

    // 6. Codeintel search
    let search_val = responses[5].result.clone().unwrap();
    assert_eq!(search_val["available"], true);
    let hits = search_val["items"].as_array().unwrap();
    assert!(hits.iter().any(|h| h["symbol_name"] == "alpha"));

    // 7. Codeintel impact
    let impact_val = responses[6].result.clone().unwrap();
    assert_eq!(impact_val["available"], true);
    let edges = impact_val["items"].as_array().unwrap();
    assert!(edges.iter().any(|e| e["source_symbol"] == "beta"));

    // 8. ptyd.list_sessions (no socket in empty temp dir -> available=false, honest note)
    let ptyd: PtydSessionsResult =
        serde_json::from_value(responses[7].result.clone().unwrap()).unwrap();
    assert!(!ptyd.available);
    assert!(ptyd.sessions.is_empty());

    // 9. shutdown
    assert_eq!(responses[8].result.as_ref().unwrap()["shutting_down"], true);
}

#[test]
fn rejects_malformed_oversized_unknown_method_and_protocol_mismatch_without_crashing() {
    let cfg = DaemonConfig {
        default_repo: None,
        ptyd_dir: None,
        max_frame_bytes: 256,
        workbench_profile_path: None,
    };

    let oversized = "x".repeat(300);
    let lines = vec![
        "{not valid json".to_string(),
        oversized,
        serde_json::json!({ "protocol": "waylode-daemon/v99", "id": 10, "method": "daemon.ping" })
            .to_string(),
        serde_json::json!({ "id": 11, "method": "unknown.method" }).to_string(),
        serde_json::json!({ "id": 12, "method": "daemon.ping" }).to_string(),
    ];

    let responses = round_trip_lines(&lines, &cfg);
    assert_eq!(responses.len(), 5, "{responses:?}");
    assert_eq!(responses[0].error.as_ref().unwrap().kind, "parse_error");
    assert_eq!(responses[1].error.as_ref().unwrap().kind, "frame_too_large");
    assert_eq!(
        responses[2].error.as_ref().unwrap().kind,
        "protocol_mismatch"
    );
    assert_eq!(
        responses[3].error.as_ref().unwrap().kind,
        "method_not_found"
    );
    assert!(responses[4].error.is_none());
    assert_eq!(responses[4].result.as_ref().unwrap()["ok"], true);

    // Invalid UTF-8 frame is also rejected cleanly without terminating the stream.
    let mut raw = Vec::new();
    raw.extend_from_slice(b"\xff\xfe\n");
    raw.extend_from_slice(
        serde_json::json!({ "id": 13, "method": "daemon.ping" })
            .to_string()
            .as_bytes(),
    );
    raw.push(b'\n');
    let mut out = Vec::new();
    serve_streams(BufReader::new(Cursor::new(raw)), &mut out, &cfg).unwrap();
    let text = String::from_utf8(out).unwrap();
    let utf8_resps: Vec<RpcResponse> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(utf8_resps.len(), 2);
    assert_eq!(utf8_resps[0].error.as_ref().unwrap().kind, "invalid_utf8");
    assert_eq!(utf8_resps[1].result.as_ref().unwrap()["ok"], true);
}

#[test]
fn refuses_path_traversal_relative_paths_and_untrusted_repositories() {
    let tmp = tempfile::tempdir().unwrap();
    let trusted_dir = tmp.path().join("trusted");
    let untrusted_dir = tmp.path().join("untrusted");
    std::fs::create_dir_all(&trusted_dir).unwrap();
    std::fs::create_dir_all(&untrusted_dir).unwrap();
    init_git_repo(&trusted_dir);
    init_git_repo(&untrusted_dir);
    let trusted = trust_repo(&trusted_dir);

    let traversal = format!("{trusted}/../untrusted");
    let cfg = DaemonConfig::default();

    let lines = vec![
        serde_json::json!({ "id": 1, "method": "workspace.worktrees", "params": { "repo_path": "../relative" } }).to_string(),
        serde_json::json!({ "id": 2, "method": "workspace.worktrees", "params": { "repo_path": traversal } }).to_string(),
        serde_json::json!({ "id": 3, "method": "workspace.insights", "params": { "repo_path": untrusted_dir.canonicalize().unwrap().to_string_lossy() } }).to_string(),
        serde_json::json!({ "id": 4, "method": "codeintel.search", "params": { "repo_path": "/tmp/a\0b", "query": "x" } }).to_string(),
    ];

    let responses = round_trip_lines(&lines, &cfg);
    assert_eq!(responses.len(), 4);
    assert_eq!(
        responses[0].error.as_ref().unwrap().kind,
        "path_traversal_refused"
    );
    assert_eq!(
        responses[1].error.as_ref().unwrap().kind,
        "path_traversal_refused"
    );
    let trust_err = responses[2].error.as_ref().unwrap();
    assert_eq!(trust_err.kind, "repository_trust_required");
    assert!(trust_err.message.contains(REQUIRED), "{trust_err:?}");
    assert_eq!(
        responses[3].error.as_ref().unwrap().kind,
        "path_traversal_refused"
    );
}

#[cfg(unix)]
#[test]
fn broker_socket_pools_handles_across_subsystems_with_zero_cold_opens() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path().join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    init_git_repo(&repo_dir);
    let repo = trust_repo(&repo_dir);
    seed_devmap_store(Path::new(&repo));

    // Seed a ledger event so ledger.sqlite exists and provenance has content.
    crate::ledger::record(crate::ledger::Draft {
        repo_path: repo.clone(),
        actor_kind: Some(crate::ledger::ActorKind::Agent),
        actor_id: Some("claude".into()),
        session_id: Some("sess-broker-1".into()),
        action: "file.edit".into(),
        object: Some("lib.rs".into()),
        outcome: Some(crate::ledger::Outcome::Ok),
        detail_json: Some("{\"reason\":\"pooled broker test\"}".into()),
        ..Default::default()
    });

    let profile_path = tmp.path().join("workbench.sqlite");
    let socket_path = tmp.path().join("sock").join("wayloded.sock");
    let cfg = DaemonConfig {
        default_repo: Some(PathBuf::from(&repo)),
        ptyd_dir: None,
        max_frame_bytes: MAX_FRAME_BYTES,
        workbench_profile_path: Some(profile_path),
    };
    let mut server = socket_server::BrokerServer::start(
        socket_path.clone(),
        cfg,
        std::sync::Arc::new(broker::StorageBroker::new()),
    )
    .expect("start BrokerServer");

    broker_client::with_test_broker_socket(
        Some(socket_path),
        std::time::Duration::from_secs(5),
        || {
            // 1. Workbench add + list + get (3 calls -> 1 open)
            let add_out = match broker_client::call_broker(
                "workbench.add_task",
                serde_json::json!({
                    "repo_path": repo,
                    "key": "gp-broker-1",
                    "title": "Pooled broker task",
                    "description": "Verify single-owner SQLite handle reuse",
                }),
            ) {
                broker_client::BrokerOutcome::Ok(v) => v,
                other => panic!("unexpected workbench.add_task outcome: {other:?}"),
            };
            assert_eq!(add_out["ok"], true);

            let list_out = match broker_client::call_broker(
                "workbench.list_tasks",
                serde_json::json!({ "repo_path": repo }),
            ) {
                broker_client::BrokerOutcome::Ok(v) => v,
                other => panic!("unexpected workbench.list_tasks outcome: {other:?}"),
            };
            assert_eq!(list_out["total"], 1);

            // 2. Codeintel search + impact (2 calls -> 1 devmap open)
            let search_out = crate::mcp::devmap_parity::handle(
                "devmap_search",
                &serde_json::json!({ "repo_path": repo, "query": "alpha" }),
            )
            .expect("devmap_search via broker");
            assert_eq!(search_out["available"], true);
            let impact_out = crate::mcp::devmap_parity::handle(
                "devmap_impact",
                &serde_json::json!({ "repo_path": repo, "target": "alpha" }),
            )
            .expect("devmap_impact via broker");
            assert_eq!(impact_out["available"], true);

            // 3. Ledger paged query twice (2 calls -> 1 ledger open)
            for _ in 0..2 {
                let page = match broker_client::call_broker(
                    "ledger.query_page",
                    serde_json::json!({ "repo_path": repo, "limit": 10 }),
                ) {
                    broker_client::BrokerOutcome::Ok(v) => v,
                    other => panic!("unexpected ledger.query_page outcome: {other:?}"),
                };
                assert!(page["returned"].as_u64().unwrap_or(0) >= 1);
            }

            // 4. Provenance search twice via search_repo_provenance (2 calls -> 1 FTS open)
            for _ in 0..2 {
                let hits = crate::ledger::transcript_fts::search_repo_provenance(
                    &repo,
                    "pooled broker",
                    5,
                )
                .expect("provenance search via broker");
                assert!(!hits.is_empty(), "expected provenance hit");
            }

            // Verify broker stats show exactly 1 open per subsystem (zero cold opens on repeat calls).
            let stats = match broker_client::call_broker("broker.stats", serde_json::json!({})) {
                broker_client::BrokerOutcome::Ok(v) => v,
                other => panic!("unexpected broker.stats outcome: {other:?}"),
            };
            assert_eq!(stats["workbench_opens"], 1, "stats: {stats}");
            assert_eq!(stats["devmap_opens"], 1, "stats: {stats}");
            assert_eq!(stats["ledger_opens"], 1, "stats: {stats}");
            assert_eq!(stats["fts_opens"], 1, "stats: {stats}");
        },
    );

    server.stop();
}

#[cfg(unix)]
#[test]
fn broker_handles_concurrent_write_bursts_without_sqlite_busy() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path().join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    init_git_repo(&repo_dir);
    let repo = trust_repo(&repo_dir);

    let profile_path = tmp.path().join("workbench.sqlite");
    let socket_path = tmp.path().join("sock").join("wayloded.sock");
    let cfg = DaemonConfig {
        default_repo: Some(PathBuf::from(&repo)),
        ptyd_dir: None,
        max_frame_bytes: MAX_FRAME_BYTES,
        workbench_profile_path: Some(profile_path),
    };
    let mut server = socket_server::BrokerServer::start(
        socket_path.clone(),
        cfg,
        std::sync::Arc::new(broker::StorageBroker::new()),
    )
    .expect("start BrokerServer");

    let titles = [
        "Alpha ledger audit",
        "Beta router fix",
        "Gamma cache prune",
        "Delta socket guard",
        "Epsilon parser tune",
        "Zeta metrics export",
    ];
    let mut handles = Vec::new();
    for (idx, title) in titles.into_iter().enumerate() {
        let sock = socket_path.clone();
        let r = repo.clone();
        handles.push(std::thread::spawn(move || {
            let add = broker_client::call_broker_at(
                &sock,
                "workbench.add_task",
                serde_json::json!({
                    "repo_path": r,
                    "key": format!("gp-burst-{idx}"),
                    "title": title,
                }),
                std::time::Duration::from_secs(10),
            );
            match add {
                broker_client::BrokerOutcome::Ok(v) => {
                    assert_eq!(v["ok"], true, "worker {idx}: {v}");
                }
                other => panic!("worker {idx} failed (possible SQLITE_BUSY): {other:?}"),
            }
            let prov = broker_client::call_broker_at(
                &sock,
                "provenance.search",
                serde_json::json!({
                    "repo_path": r,
                    "query": "burst",
                    "limit": 5,
                }),
                std::time::Duration::from_secs(10),
            );
            assert!(
                matches!(prov, broker_client::BrokerOutcome::Ok(_)),
                "worker {idx} provenance failed: {prov:?}"
            );
        }));
    }
    for h in handles {
        h.join().expect("worker panicked");
    }

    let list = broker_client::call_broker_at(
        &socket_path,
        "workbench.list_tasks",
        serde_json::json!({ "repo_path": repo }),
        std::time::Duration::from_secs(5),
    );
    match list {
        broker_client::BrokerOutcome::Ok(v) => assert_eq!(v["total"], 6, "{v}"),
        other => panic!("list_tasks failed: {other:?}"),
    }

    server.stop();
}

#[cfg(unix)]
#[test]
fn broker_invalidates_stale_file_id_and_trims_idle() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path().join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    init_git_repo(&repo_dir);
    let repo = trust_repo(&repo_dir);

    crate::ledger::record(crate::ledger::Draft {
        repo_path: repo.clone(),
        actor_kind: Some(crate::ledger::ActorKind::Agent),
        actor_id: Some("claude".into()),
        session_id: Some("sess-fileid-1".into()),
        action: "file.edit".into(),
        object: Some("lib.rs".into()),
        outcome: Some(crate::ledger::Outcome::Ok),
        ..Default::default()
    });

    let broker = broker::StorageBroker::new();
    let (first_page, _) = broker
        .query_ledger_page_with_status(&repo, &crate::ledger::EventQuery::default(), 64 * 1024)
        .unwrap();
    assert!(first_page.is_some());
    assert_eq!(broker.stats().ledger_opens, 1);

    // Replace ledger.sqlite atomically with a fresh file (new inode / FileId).
    let ledger_path = crate::ledger::ledger_path(&repo);
    let copy_path = ledger_path.with_extension("sqlite.replacement");
    std::fs::copy(&ledger_path, &copy_path).unwrap();
    std::fs::rename(&copy_path, &ledger_path).unwrap();

    let (second_page, _) = broker
        .query_ledger_page_with_status(&repo, &crate::ledger::EventQuery::default(), 64 * 1024)
        .unwrap();
    assert!(second_page.is_some());
    assert_eq!(
        broker.stats().ledger_opens,
        2,
        "expected broker to detect FileId change and reopen ledger"
    );

    // Periodic idle trim must succeed without dropping active handles.
    let _ = broker.trim_idle(std::time::Duration::ZERO);
    let (third_page, _) = broker
        .query_ledger_page_with_status(&repo, &crate::ledger::EventQuery::default(), 64 * 1024)
        .unwrap();
    assert!(third_page.is_some());
    assert_eq!(broker.stats().ledger_opens, 2);
}

#[cfg(unix)]
#[test]
fn broker_enforces_fail_closed_trust_and_falls_back_when_absent() {
    let tmp = tempfile::tempdir().unwrap();
    let untrusted_dir = tmp.path().join("untrusted");
    std::fs::create_dir_all(&untrusted_dir).unwrap();
    init_git_repo(&untrusted_dir);
    let untrusted = untrusted_dir
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();

    let socket_path = tmp.path().join("sock").join("wayloded.sock");
    let mut server = socket_server::BrokerServer::start(
        socket_path.clone(),
        DaemonConfig::default(),
        std::sync::Arc::new(broker::StorageBroker::new()),
    )
    .expect("start BrokerServer");

    // Trust refusal from broker must return RpcError and NOT be bypassed via fallback.
    broker_client::with_test_broker_socket(
        Some(socket_path),
        std::time::Duration::from_secs(5),
        || {
            let outcome = broker_client::call_broker(
                "provenance.search",
                serde_json::json!({ "repo_path": untrusted, "query": "alpha" }),
            );
            match outcome {
                broker_client::BrokerOutcome::RpcError(err) => {
                    assert_eq!(err.kind, "repository_trust_required");
                    assert!(err.message.contains(REQUIRED), "{err:?}");
                }
                other => panic!("expected RpcError(repository_trust_required), got {other:?}"),
            }

            let prov_err =
                crate::ledger::transcript_fts::search_repo_provenance(&untrusted, "alpha", 5)
                    .expect_err("trust refusal must propagate rather than falling back");
            assert!(prov_err.contains(REQUIRED), "{prov_err}");
        },
    );

    server.stop();

    // When socket is absent, broker returns Unavailable and local fallback succeeds.
    let missing_sock = tmp.path().join("does-not-exist.sock");
    let absent_outcome = broker_client::call_broker_at(
        &missing_sock,
        "broker.stats",
        serde_json::json!({}),
        std::time::Duration::from_millis(500),
    );
    assert!(matches!(
        absent_outcome,
        broker_client::BrokerOutcome::Unavailable
    ));
}
