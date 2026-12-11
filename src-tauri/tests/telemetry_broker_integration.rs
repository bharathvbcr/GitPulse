mod common;

use std::time::Duration;
use waylode_lib::telemetry_broker::attribution::{
    attribute_worktree_write, parse_unified_diff, AttributionCandidate,
};
use waylode_lib::telemetry_broker::socket::{report_touched_file, socket_path, BrokerSocketFrame};
use waylode_lib::telemetry_broker::{now_unix_ms, PlanStepStatus, TelemetryBroker};

#[test]
fn ingests_all_six_vendors_and_degrades_malformed_lines_gracefully() {
    let broker = TelemetryBroker::new();
    let now = now_unix_ms();

    // 1. Claude: TodoWrite + TaskCreate + TaskUpdate + structuredPatch
    let claude_todo = r#"{"type":"assistant","sessionId":"cl-int-1","cwd":"/repo/wt-a","message":{"content":[{"type":"tool_use","id":"tu-1","name":"TodoWrite","input":{"todos":[{"id":"t1","content":"Audit broker","status":"completed"},{"id":"t2","content":"Wire drawer","activeForm":"Wiring drawer","status":"in_progress"}]}}]}}"#;
    let claude_task_create = r#"{"type":"assistant","sessionId":"cl-int-1","cwd":"/repo/wt-a","message":{"content":[{"type":"tool_use","id":"tu-2","name":"TaskCreate","input":{"taskId":"t3","subject":"Run integration tests","status":"pending"}}]}}"#;
    let claude_task_update = r#"{"type":"assistant","sessionId":"cl-int-1","cwd":"/repo/wt-a","message":{"content":[{"type":"tool_use","id":"tu-3","name":"TaskUpdate","input":{"taskId":"t3","status":"in_progress","activeForm":"Running integration tests"}}]}}"#;
    let claude_patch = r#"{"type":"user","sessionId":"cl-int-1","cwd":"/repo/wt-a","toolUseResult":{"filePath":"src/lib.rs","structuredPatch":[{"oldStart":10,"oldLines":2,"newStart":10,"newLines":3,"lines":[" fn a() {","-    old();","+    new();","+    extra();"," }"]}]}}"#;

    broker.ingest_vendor_line(
        "claude",
        claude_todo,
        Some(100),
        None,
        Some("/repo/wt-a"),
        now,
        None,
    );
    broker.ingest_vendor_line(
        "claude",
        claude_task_create,
        Some(100),
        None,
        Some("/repo/wt-a"),
        now + 1,
        None,
    );
    broker.ingest_vendor_line(
        "claude",
        claude_task_update,
        Some(100),
        None,
        Some("/repo/wt-a"),
        now + 2,
        None,
    );
    broker.ingest_vendor_line(
        "claude",
        claude_patch,
        Some(100),
        None,
        Some("/repo/wt-a"),
        now + 3,
        None,
    );

    // 2. Codex: mavi_codex_plan + mavi_codex_diff
    let codex_plan = r#"{"type":"mavi_codex_plan","session_id":"cx-int-2","cwd":"/repo/wt-b","entries":[{"step":"Check IPC","status":"completed"},{"step":"Verify hunks","status":"in_progress"}]}"#;
    let codex_diff = r#"{"type":"mavi_codex_diff","session_id":"cx-int-2","cwd":"/repo/wt-b","diff":"diff --git a/src/app.ts b/src/app.ts\n--- a/src/app.ts\n+++ b/src/app.ts\n@@ -1,2 +1,3 @@\n const a = 1;\n-const b = 2;\n+const b = 3;\n+const c = 4;\n","files":["src/app.ts"]}"#;
    broker.ingest_vendor_line(
        "codex",
        codex_plan,
        Some(101),
        None,
        Some("/repo/wt-b"),
        now + 4,
        None,
    );
    broker.ingest_vendor_line(
        "codex",
        codex_diff,
        Some(101),
        None,
        Some("/repo/wt-b"),
        now + 5,
        None,
    );

    // 3. Antigravity, Cursor, DevCouncil, Manvi
    broker.ingest_vendor_line(
        "antigravity",
        r#"{"session_id":"ag-int-3","cwd":"/repo/wt-c","status":"busy","file":"plan.md"}"#,
        Some(102),
        None,
        Some("/repo/wt-c"),
        now + 6,
        None,
    );
    broker.ingest_vendor_line(
        "cursor",
        r#"{"session_id":"cur-int-4","cwd":"/repo/wt-d","state":"working"}"#,
        Some(103),
        None,
        Some("/repo/wt-d"),
        now + 7,
        None,
    );
    broker.ingest_vendor_line(
        "devcouncil",
        r#"{"session_id":"dc-int-5","cwd":"/repo/wt-e","state":"idle"}"#,
        Some(104),
        None,
        Some("/repo/wt-e"),
        now + 8,
        None,
    );
    broker.ingest_vendor_line(
        "manvi",
        r#"{"session_id":"mv-int-6","cwd":"/repo/wt-f","status":"waiting_input"}"#,
        Some(105),
        None,
        Some("/repo/wt-f"),
        now + 9,
        None,
    );

    // Malformed line must not panic and must not corrupt state.
    broker.ingest_vendor_line(
        "claude",
        "not valid json {{{",
        Some(100),
        None,
        Some("/repo/wt-a"),
        now + 10,
        None,
    );

    let snap = broker.snapshot(now + 11);
    assert!(snap.live);
    assert_eq!(snap.sessions.len(), 6);

    let claude = snap.sessions.iter().find(|s| s.kind == "claude").unwrap();
    assert_eq!(claude.session_id.as_deref(), Some("cl-int-1"));
    assert_eq!(claude.plan.len(), 3);
    assert_eq!(claude.plan[2].status, PlanStepStatus::InProgress);
    assert_eq!(claude.files.len(), 1);
    assert_eq!(claude.files[0].path, "src/lib.rs");
    assert_eq!(claude.files[0].added, 2);
    assert_eq!(claude.files[0].removed, 1);

    let codex = snap.sessions.iter().find(|s| s.kind == "codex").unwrap();
    assert_eq!(codex.plan.len(), 2);
    assert_eq!(codex.files.len(), 1);
    assert_eq!(codex.files[0].path, "src/app.ts");
    assert_eq!(codex.files[0].added, 2);
    assert_eq!(codex.files[0].removed, 1);
    assert_eq!(codex.files[0].hunks.len(), 1);

    // Broker enrichment lookup for live_sessions (including cursor)
    let enrich = broker
        .enrichment_for("cursor", 103, None, "/repo/wt-d")
        .expect("cursor enrichment should be present");
    assert_eq!(enrich.session_id.as_deref(), Some("cur-int-4"));
    assert_eq!(enrich.state, "working");
}

#[test]
fn worktree_file_watcher_attributes_writes_and_parses_unified_diff() {
    let broker = TelemetryBroker::new();
    let now = now_unix_ms();

    broker.ingest_vendor_line(
        "codex",
        r#"{"session_id":"cx-watch","cwd":"/tmp/wt-watch","status":"busy"}"#,
        Some(200),
        None,
        Some("/tmp/wt-watch"),
        now,
        None,
    );

    let attributed = broker.record_worktree_file_change(
        "/tmp/wt-watch",
        "src/main.rs",
        Some(200),
        None,
        "watcher",
        now + 50,
    );
    assert!(attributed.is_some());

    let snap = broker.snapshot(now + 60);
    let sess = snap.sessions.iter().find(|s| s.pid == Some(200)).unwrap();
    assert!(sess.files.iter().any(|f| f.path == "src/main.rs"));

    // Verify direct attribution helper + diff parser
    let parsed = parse_unified_diff(
        "diff --git a/foo/bar.ts b/foo/bar.ts\n@@ -1,1 +1,2 @@\n-old\n+new\n+added\n",
        &[],
        now,
        "broker_diff",
    );
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].path, "foo/bar.ts");
    assert_eq!(parsed[0].added, 2);
    assert_eq!(parsed[0].removed, 1);

    let candidates = [AttributionCandidate {
        key: "codex:pid:200".to_string(),
        worktree_path: "/tmp/wt-watch".to_string(),
        pid: Some(200),
        active: true,
        updated_at_ms: now,
    }];
    assert_eq!(
        attribute_worktree_write(&candidates, "/tmp/wt-watch", Some(200), now + 10),
        Some("codex:pid:200".to_string())
    );
}

#[cfg(unix)]
#[test]
fn cross_platform_broker_socket_delivers_touched_file_frame() {
    use std::io::Read;
    use std::os::unix::net::UnixListener;

    let tmp = tempfile::tempdir().expect("tempdir");
    let sock = socket_path(tmp.path());
    let listener = UnixListener::bind(&sock).expect("bind broker unix socket");

    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept client");
        let mut buf = String::new();
        stream.read_to_string(&mut buf).expect("read frame");
        serde_json::from_str::<BrokerSocketFrame>(buf.trim()).expect("parse frame")
    });

    let sent = report_touched_file(
        tmp.path(),
        Some("term-1".to_string()),
        Some(4242),
        "/repo/wt-sock".to_string(),
        "src/lib/agents/broker.ts".to_string(),
        false,
        Duration::from_millis(500),
    );
    assert!(
        sent,
        "report_touched_file should succeed against local broker socket"
    );

    let frame = handle.join().expect("listener thread join");
    match frame {
        BrokerSocketFrame::TouchedFile {
            terminal_id,
            pid,
            repo,
            path,
            artifact,
            ..
        } => {
            assert_eq!(terminal_id.as_deref(), Some("term-1"));
            assert_eq!(pid, Some(4242));
            assert_eq!(repo, "/repo/wt-sock");
            assert_eq!(path, "src/lib/agents/broker.ts");
            assert!(!artifact);
        }
    }
}
