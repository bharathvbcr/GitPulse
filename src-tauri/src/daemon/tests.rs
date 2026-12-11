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

#[test]
fn wayloded_a2a_and_terminal_orchestrate_enforce_trust_and_hop_limits() {
    let serial = crate::test_support::env::env_serial();
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let _env = crate::test_support::env::bind_env(&serial)
        .set("HOME", &home)
        .set("XDG_CONFIG_HOME", home.join(".config"));

    let trusted_dir = tmp.path().join("trusted");
    let untrusted_dir = tmp.path().join("untrusted");
    std::fs::create_dir_all(&trusted_dir).unwrap();
    std::fs::create_dir_all(&untrusted_dir).unwrap();
    init_git_repo(&trusted_dir);
    init_git_repo(&untrusted_dir);
    let trusted = trust_repo(&trusted_dir);
    let untrusted = untrusted_dir
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();

    // Register a live Codex peer with deterministic non-UUID session key.
    let self_pid = std::process::id();
    let self_stamp = crate::workbench::process_birth::stamp(self_pid);
    let sid = "codex-daemon-session-1";
    crate::engine::agent_bus::upsert_peer(
        &trusted,
        crate::engine::agent_bus::PeerUpsert {
            peer_id: Some("codex:worker".into()),
            provider: "codex".into(),
            surface: "terminal".into(),
            provider_session_id: Some(sid.into()),
            worktree_path: trusted.clone(),
            branch: Some("main".into()),
            turn_state: Some("idle".into()),
            auto_wake: Some(true),
            pid: Some(self_pid),
            proc_start_ns: self_stamp.as_ref().map(|s| s.start_ns),
            proc_identity: self_stamp.map(|s| s.identity),
            ..Default::default()
        },
    )
    .unwrap();

    // Post a message at hop == max_hops to verify hop-limit enforcement.
    crate::engine::agent_bus::post_peer_message_in_reply_to(
        &trusted,
        crate::engine::agent_bus::MessageOrigin::Agent,
        "claude:lead",
        Some("codex:worker"),
        Some("thr-hop"),
        "note",
        "at hop limit",
        Some("main"),
        Some("msg-hop-max"),
        None,
        6,
        6,
    )
    .unwrap();

    // Post a normal message (hop 1 < max_hops 6) with an active mailbox waiter.
    crate::engine::agent_bus::post_peer_message_in_reply_to(
        &trusted,
        crate::engine::agent_bus::MessageOrigin::Agent,
        "claude:lead",
        Some("codex:worker"),
        Some("thr-ok"),
        "note",
        "wake up",
        Some("main"),
        Some("msg-ok"),
        None,
        1,
        6,
    )
    .unwrap();
    let mailbox = crate::agent_mailbox::Mailbox::at_default().unwrap();
    let mb_for_thread = crate::agent_mailbox::Mailbox::at_default().unwrap();
    let sid_owned = sid.to_owned();
    let waiter_thread = std::thread::spawn(move || {
        let _ = mb_for_thread.wait(&sid_owned, std::time::Duration::from_secs(5));
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while !mailbox.listening(sid, std::time::SystemTime::now())
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    assert!(mailbox.listening(sid, std::time::SystemTime::now()));

    let cfg = DaemonConfig::default();
    let lines = vec![
        serde_json::json!({ "id": 1, "method": "daemon.capabilities" }).to_string(),
        serde_json::json!({
            "id": 2,
            "method": "a2a.deliver",
            "params": { "repo_path": untrusted, "peer_id": "codex:worker", "msg_id": "msg-ok" }
        })
        .to_string(),
        serde_json::json!({
            "id": 3,
            "method": "a2a.deliver",
            "params": { "repo_path": trusted, "peer_id": "codex:worker", "msg_id": "msg-hop-max" }
        })
        .to_string(),
        serde_json::json!({
            "id": 4,
            "method": "a2a.deliver",
            "params": { "repo_path": trusted, "peer_id": "codex:worker", "msg_id": "msg-ok" }
        })
        .to_string(),
        serde_json::json!({
            "id": 5,
            "method": "a2a.kickoff",
            "params": { "repo_path": untrusted, "prompt": "do work" }
        })
        .to_string(),
        serde_json::json!({
            "id": 6,
            "method": "a2a.kickoff",
            "params": { "repo_path": trusted, "prompt": "   " }
        })
        .to_string(),
        serde_json::json!({
            "id": 7,
            "method": "terminal.orchestrate",
            "params": {
                "repo_path": untrusted,
                "call": { "op": "list", "repo_path": untrusted }
            }
        })
        .to_string(),
        serde_json::json!({
            "id": 8,
            "method": "terminal.orchestrate",
            "params": {
                "repo_path": format!("{trusted}/../untrusted"),
                "call": { "op": "list", "repo_path": trusted }
            }
        })
        .to_string(),
    ];

    let responses = round_trip_lines(&lines, &cfg);
    assert_eq!(responses.len(), 8);

    // 1. Capabilities advertise the 3 new methods.
    let methods: Vec<String> =
        serde_json::from_value(responses[0].result.as_ref().unwrap()["methods"].clone()).unwrap();
    for m in ["a2a.deliver", "a2a.kickoff", "terminal.orchestrate"] {
        assert!(methods.iter().any(|x| x == m), "missing {m} in {methods:?}");
    }

    // 2. a2a.deliver refuses untrusted repo.
    assert_eq!(
        responses[1].error.as_ref().unwrap().kind,
        "repository_trust_required"
    );

    // 3. a2a.deliver enforces max_hops.
    assert_eq!(
        responses[2].result.as_ref().unwrap()["delivery_outcome"],
        "paused_hop_limit"
    );

    // 4. a2a.deliver wakes peer with active mailbox waiter.
    assert_eq!(
        responses[3].result.as_ref().unwrap()["delivery_outcome"],
        "woken_immediately"
    );

    // 5. a2a.kickoff refuses untrusted repo.
    assert_eq!(
        responses[4].error.as_ref().unwrap().kind,
        "repository_trust_required"
    );

    // 6. a2a.kickoff refuses empty prompt.
    assert_eq!(responses[5].error.as_ref().unwrap().kind, "invalid_params");

    // 7. terminal.orchestrate refuses untrusted repo.
    assert_eq!(
        responses[6].error.as_ref().unwrap().kind,
        "repository_trust_required"
    );

    // 8. terminal.orchestrate refuses path traversal.
    assert_eq!(
        responses[7].error.as_ref().unwrap().kind,
        "path_traversal_refused"
    );

    let _ = mailbox.deposit(sid, "wake-done", "done", std::time::SystemTime::now());
    let _ = waiter_thread.join();
}
