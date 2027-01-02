// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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

    conn.execute_batch(include_str!("../../tests/fixtures/devmap_edge_rows.sql"))
        .unwrap();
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
        ..Default::default()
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
        ..Default::default()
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
fn campaign_rpc_lifecycle_enforces_consent_and_runs_diamond_dag() {
    use crate::campaigns::{
        AgreedCampaign, CampaignAgentRun, CampaignDagView, CampaignNodeLaunchRequest,
        CampaignNodeLauncher, CampaignRunner, NodeRole,
    };
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;
    use std::time::Duration;

    struct MockLauncher;
    impl CampaignNodeLauncher for MockLauncher {
        fn run(
            &self,
            req: CampaignNodeLaunchRequest,
            _limit: Duration,
            _cancel: &AtomicBool,
        ) -> CampaignAgentRun {
            let wt = std::path::Path::new(&req.worktree_path);
            let reply = match req.role {
                NodeRole::Author => {
                    std::fs::write(wt.join(format!("{}.txt", req.node_id)), "ok\n").unwrap();
                    "Implemented.".to_string()
                }
                NodeRole::Verifier => {
                    let head = crate::engine::git_cli::git_text(wt, &["rev-parse", "HEAD"])
                        .unwrap()
                        .trim()
                        .to_string();
                    format!("Verified.\nVERDICT: PASS {head}")
                }
            };
            CampaignAgentRun {
                reply: Ok(reply),
                still_running: None,
            }
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path().join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    init_git_repo(&repo_dir);
    std::fs::create_dir_all(repo_dir.join(".waylode")).unwrap();
    std::fs::write(
        repo_dir.join(".waylode/ci.toml"),
        "[[step]]\nname = \"ok\"\nprogram = \"cargo\"\nargs = [\"--version\"]\n",
    )
    .unwrap();
    // Committed: a landing runs the checks of the commit that lands.
    crate::test_support::git_in(&repo_dir, &["add", ".waylode/ci.toml"]);
    crate::test_support::git_in(&repo_dir, &["commit", "-q", "-m", "checks"]);
    crate::test_support::git_in(&repo_dir, &["config", "user.name", "Test"]);
    crate::test_support::git_in(&repo_dir, &["config", "user.email", "test@example.com"]);
    let repo = trust_repo(&repo_dir);

    let runner = Arc::new(CampaignRunner::new());
    let cfg = DaemonConfig {
        default_repo: Some(std::path::PathBuf::from(&repo)),
        campaign_runner: Some(Arc::clone(&runner)),
        campaign_launcher: Some(Arc::new(MockLauncher)),
        ..DaemonConfig::default()
    };

    // 1. Create a diamond campaign via daemon RPC.
    let create_req = serde_json::json!({
        "id": 1,
        "method": "campaign.create",
        "params": {
            "repo_path": repo,
            "title": "Daemon Diamond",
            "max_parallel": 2,
            "nodes": [
                { "id": "a1", "title": "Author 1", "depends_on": [], "launcher": "claude", "role": "author" },
                { "id": "a2", "title": "Author 2", "depends_on": [], "launcher": "claude", "role": "author" },
                { "id": "verify", "title": "Verify", "depends_on": ["a1", "a2"], "launcher": "codex", "role": "verifier" }
            ]
        }
    })
    .to_string();
    let resps = round_trip_lines(&[create_req], &cfg);
    assert!(resps[0].error.is_none(), "{:?}", resps[0].error);
    let created: CampaignDagView =
        serde_json::from_value(resps[0].result.clone().unwrap()).unwrap();
    assert_eq!(created.status, "pending");

    // 2. List & status.
    let list_status = round_trip_lines(
        &[
            serde_json::json!({ "id": 2, "method": "campaign.list", "params": { "repo_path": repo } }).to_string(),
            serde_json::json!({ "id": 3, "method": "campaign.status", "params": { "repo_path": repo, "campaign_id": created.id } }).to_string(),
        ],
        &cfg,
    );
    assert_eq!(
        list_status[0]
            .result
            .as_ref()
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(list_status[1].result.as_ref().unwrap()["id"], created.id);

    // 3. Start without consent is refused.
    let agreed = AgreedCampaign::of(&created);
    let unconsented_start = serde_json::json!({
        "id": 4,
        "method": "campaign.start",
        "params": {
            "repo_path": repo,
            "campaign_id": created.id,
            "agreed": agreed,
            "acknowledged": false
        }
    })
    .to_string();
    let resps = round_trip_lines(&[unconsented_start], &cfg);
    assert!(resps[0].error.is_some(), "start without consent must fail");

    // 4. Start with consent runs to verified.
    let consented_start = serde_json::json!({
        "id": 5,
        "method": "campaign.start",
        "params": {
            "repo_path": repo,
            "campaign_id": created.id,
            "agreed": agreed,
            "acknowledged": true
        }
    })
    .to_string();
    let resps = round_trip_lines(&[consented_start], &cfg);
    assert!(resps[0].error.is_none(), "{:?}", resps[0].error);

    crate::test_support::env::wait_until(Duration::from_secs(30), || {
        !runner.is_live(&repo, &created.id)
    });

    let status_after = round_trip_lines(
        &[serde_json::json!({ "id": 6, "method": "campaign.status", "params": { "repo_path": repo, "campaign_id": created.id } }).to_string()],
        &cfg,
    );
    assert_eq!(
        status_after[0].result.as_ref().unwrap()["status"],
        "verified"
    );

    // 5. Land without consent is refused; land with consent succeeds.
    let unconsented_land = serde_json::json!({
        "id": 7,
        "method": "campaign.land",
        "params": { "repo_path": repo, "campaign_id": created.id, "acknowledged": false }
    })
    .to_string();
    let resps = round_trip_lines(&[unconsented_land], &cfg);
    assert!(resps[0].error.is_some(), "land without consent must fail");

    let consented_land = serde_json::json!({
        "id": 8,
        "method": "campaign.land",
        "params": { "repo_path": repo, "campaign_id": created.id, "acknowledged": true }
    })
    .to_string();
    let resps = round_trip_lines(&[consented_land], &cfg);
    assert!(resps[0].error.is_none(), "{:?}", resps[0].error);
    assert_eq!(resps[0].result.as_ref().unwrap()["status"], "landed");
    assert!(std::path::Path::new(&repo).join("a1.txt").exists());
    assert!(std::path::Path::new(&repo).join("a2.txt").exists());
}

#[test]
fn daemon_workload_status_and_stdio_refusal_of_apply_staged() {
    let cfg = DaemonConfig::default();
    let lines = vec![
        serde_json::json!({ "id": 1, "method": "daemon.workload_status", "params": {} })
            .to_string(),
        serde_json::json!({
            "id": 2,
            "method": "updater.apply_staged",
            "params": {
                "staged": {
                    "version": "9.9.9",
                    "channel": "oss-stable",
                    "platform": "linux-x86_64-headless-suite",
                    "file_name": "suite.tar.gz",
                    "sha256": "0000",
                    "signature": "sig",
                    "staged_path": "/tmp/suite.tar.gz",
                    "size_bytes": 10,
                    "staged_at_unix": 0,
                    "is_downgrade": false
                },
                "install_target": "/tmp/bin",
                "force": false
            }
        })
        .to_string(),
    ];

    let responses = round_trip_lines(&lines, &cfg);
    assert_eq!(responses.len(), 2, "{responses:?}");

    let status: DaemonWorkloadStatusResult =
        serde_json::from_value(responses[0].result.clone().unwrap()).unwrap();
    assert_eq!(status.phase, DaemonLifecyclePhase::Running);
    assert_eq!(status.active_rpcs, 0);
    assert_eq!(status.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(status.pid, std::process::id());

    let err = responses[1]
        .error
        .as_ref()
        .expect("stdio must refuse apply_staged");
    assert_eq!(err.kind, "unsupported_transport");
}

#[test]
fn daemon_lifecycle_blocks_mutating_work_while_draining_and_restores_running_on_abort() {
    let lc = Arc::new(DaemonLifecycle::new());
    assert_eq!(lc.phase(), DaemonLifecyclePhase::Running);

    let active = lc
        .try_enter_rpc("workspace.worktrees")
        .expect("enter while Running")
        .expect("tracked RPC guard");
    assert_eq!(lc.active_rpcs(), 1);

    let drain = lc.begin_drain().expect("begin drain");
    assert_eq!(lc.phase(), DaemonLifecyclePhase::Draining);

    // Non-status RPCs are refused while draining.
    let refused = lc.try_enter_rpc("workspace.worktrees");
    assert!(refused.is_err());
    assert_eq!(refused.err().unwrap().kind, "daemon_draining");

    // Status probes remain allowed while draining.
    assert!(lc.try_enter_rpc("daemon.ping").unwrap().is_none());
    assert!(lc
        .try_enter_rpc("daemon.workload_status")
        .unwrap()
        .is_none());

    // Wait times out while active RPC is still held.
    assert_eq!(lc.wait_for_idle(Duration::from_millis(30)), Err(1));

    // Dropping the active RPC lets wait_for_idle succeed immediately.
    drop(active);
    assert_eq!(lc.wait_for_idle(Duration::from_millis(200)), Ok(()));

    // Transition to ApplyingUpdate, then drop DrainGuard without commit -> restores Running.
    drain.enter_applying_update();
    assert_eq!(lc.phase(), DaemonLifecyclePhase::ApplyingUpdate);
    drop(drain);
    assert_eq!(lc.phase(), DaemonLifecyclePhase::Running);
}

#[test]
fn updater_apply_staged_enforces_disabled_enterprise_policy_even_with_force() {
    let tmp = tempfile::tempdir().unwrap();
    let policy_dir = tmp.path().join("managed-policy");
    std::fs::create_dir_all(&policy_dir).unwrap();
    std::fs::write(
        policy_dir.join("policy.json"),
        r#"{"updates_disabled": true}"#,
    )
    .unwrap();
    let _policy_guard = crate::enterprise_policy::test_managed::Managed::at(&policy_dir);

    let lc = Arc::new(DaemonLifecycle::new());
    let cfg = DaemonConfig::default();
    let req = RpcRequest {
        protocol: Some(PROTOCOL_VERSION.to_string()),
        id: serde_json::json!(1),
        method: "updater.apply_staged".to_string(),
        params: serde_json::json!({
            "staged": {
                "version": "9.9.9",
                "channel": "oss-stable",
                "platform": "linux-x86_64-headless-suite",
                "file_name": "suite.tar.gz",
                "sha256": "0000",
                "signature": "sig",
                "staged_path": "/tmp/suite.tar.gz",
                "size_bytes": 10,
                "staged_at_unix": 0,
                "is_downgrade": false
            },
            "install_target": tmp.path().join("bin").to_string_lossy(),
            "force": true
        }),
        timeout_ms: None,
    };

    let outcome =
        handlers::dispatch_request(req, &cfg, Instant::now(), &lc, DaemonTransport::UnixSocket);
    assert!(!outcome.should_exit);
    let err = outcome
        .response
        .error
        .expect("disabled enterprise policy must fail closed even with force=true");
    assert_eq!(err.kind, "disabled_by_policy");
    assert_eq!(lc.phase(), DaemonLifecyclePhase::Running);
}

#[test]
fn drain_and_shutdown_waits_for_running_requests_and_takes_no_new_ones() {
    let cfg = DaemonConfig::default();
    let call = |lc: &Arc<DaemonLifecycle>, method: &str, params: serde_json::Value| {
        handlers::dispatch_request(
            RpcRequest {
                protocol: Some(PROTOCOL_VERSION.to_string()),
                id: serde_json::json!(1),
                method: method.to_string(),
                params,
                timeout_ms: None,
            },
            &cfg,
            Instant::now(),
            lc,
            DaemonTransport::UnixSocket,
        )
    };

    // A request that outlasts the limit is reported, and the daemon stops.
    let lc = Arc::new(DaemonLifecycle::new());
    let running = lc.try_enter_rpc("workspace.worktrees").unwrap();
    let stopped = call(
        &lc,
        "daemon.drain_and_shutdown",
        serde_json::json!({ "timeout_ms": 50 }),
    );
    assert!(stopped.should_exit);
    let drain: DrainAndShutdownResult =
        serde_json::from_value(stopped.response.result.clone().unwrap()).unwrap();
    assert!(drain.ok && drain.shutting_down);
    assert!(!drain.drained);
    assert_eq!(drain.remaining_active_rpcs, 1);
    drop(running);

    // Nothing new starts on the way out, while status probes still answer.
    let refused = call(&lc, "workspace.worktrees", serde_json::json!({}));
    assert_eq!(refused.response.error.unwrap().kind, "daemon_draining");
    let probed = call(&lc, "daemon.workload_status", serde_json::json!({}));
    let status: DaemonWorkloadStatusResult =
        serde_json::from_value(probed.response.result.unwrap()).unwrap();
    assert_eq!(status.phase, DaemonLifecyclePhase::Draining);
    assert!(!status.ready_for_update);

    // With nothing running, all of it drained.
    let idle = call(
        &Arc::new(DaemonLifecycle::new()),
        "daemon.drain_and_shutdown",
        serde_json::json!({}),
    );
    let drain: DrainAndShutdownResult =
        serde_json::from_value(idle.response.result.unwrap()).unwrap();
    assert_eq!(drain.remaining_active_rpcs, 0);
    assert_eq!(drain.remaining_campaigns, 0);
}

#[test]
fn a_request_counts_as_running_until_its_reply_is_written() {
    let lc = Arc::new(DaemonLifecycle::new());
    let outcome = handlers::dispatch_request(
        RpcRequest {
            protocol: None,
            id: serde_json::json!(1),
            method: "no.such_method".to_string(),
            params: serde_json::json!({}),
            timeout_ms: None,
        },
        &DaemonConfig::default(),
        Instant::now(),
        &lc,
        DaemonTransport::UnixSocket,
    );
    assert_eq!(
        outcome.response.error.as_ref().unwrap().kind,
        "method_not_found"
    );
    assert_eq!(lc.active_rpcs(), 1);
    drop(outcome);
    assert_eq!(lc.active_rpcs(), 0);
}

#[cfg(unix)]
#[test]
fn serve_unix_socket_drains_and_removes_socket_on_drain_and_shutdown() {
    let tmp = tempfile::tempdir().unwrap();
    let sock_path = tmp.path().join("wayloded-drain.sock");
    let sock_for_server = sock_path.clone();

    let server =
        std::thread::spawn(move || serve_unix_socket(&sock_for_server, DaemonConfig::default()));

    let deadline = Instant::now() + Duration::from_secs(3);
    while std::os::unix::net::UnixStream::connect(&sock_path).is_err() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for test unix socket"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    let status_val = call_daemon_rpc_with_timeout(
        "daemon.workload_status",
        serde_json::json!({}),
        Some(&sock_path),
        Duration::from_secs(3),
    )
    .expect("daemon.workload_status over unix socket");
    let status: DaemonWorkloadStatusResult = serde_json::from_value(status_val).unwrap();
    assert_eq!(status.pid, std::process::id());
    assert_eq!(status.active_rpcs, 0);

    let drain_val = call_daemon_rpc_with_timeout(
        "daemon.drain_and_shutdown",
        serde_json::json!({ "timeout_ms": 1000 }),
        Some(&sock_path),
        Duration::from_secs(3),
    )
    .expect("daemon.drain_and_shutdown over unix socket");
    let drain: DrainAndShutdownResult = serde_json::from_value(drain_val).unwrap();
    assert!(drain.ok && drain.shutting_down);

    server
        .join()
        .expect("server thread panicked")
        .expect("server exit ok");
    assert!(
        !sock_path.exists(),
        "serve_unix_socket must remove socket file on clean exit"
    );
}
