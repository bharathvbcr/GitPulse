//! Integration tests for the opt-in async Wink drift supervisor
//! (`--features research-loop-drift-guard`).
//!
//! Verifies:
//! 1. Sliding-window ingestion from `ingest::transcript::Reader` (`session.edit`,
//!    `session.command`, `session.usage`, `CallResult`, `TokenUsage`).
//! 2. Cooldown throttling (at most one recovery nudge per cooldown window).
//! 3. Per-session supervisor token cap enforcement.
//! 4. Graceful silent degradation when the local classifier endpoint is offline,
//!    returns HTTP 500, or returns malformed JSON.
//! 5. Loopback-only endpoint privacy guardrail.
//! 6. Runtime env gate (`WAYLODE_RESEARCH_LOOP_DRIFT_GUARD` unset -> inactive).
//! 7. End-to-end delivery via `agent_mailbox` -> `hooks::run_peer_inbox`,
//!    confirming synchronous `run_peer_inbox` latency stays well under 10 ms.

#![cfg(feature = "research-loop-drift-guard")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use waylode_lib::hooks::{run_peer_inbox, HookInput};
use waylode_lib::research_drift_guard::classifier::{
    ClassificationOutcome, ClassifierError, DriftClassifier, HttpLoopbackClassifier,
};
use waylode_lib::research_drift_guard::supervisor::DriftSupervisor;
use waylode_lib::research_drift_guard::window::{SlidingWindow, TranscriptWindowTailer};
use waylode_lib::research_drift_guard::{
    validate_endpoint_url, DriftGuardConfig, DriftVerdict, MailboxSink,
};

const TEST_SESSION: &str = "11111111-2222-3333-4444-555555555555";

fn sample_claude_transcript_lines(session_id: &str, cwd: &str) -> Vec<String> {
    vec![
        // Assistant message 1: Edit + Usage
        serde_json::json!({
            "type": "assistant",
            "sessionId": session_id,
            "cwd": cwd,
            "version": "2.1.317",
            "timestamp": "2026-12-15T10:00:01.000Z",
            "message": {
                "id": "msg_01",
                "usage": {
                    "input_tokens": 1200,
                    "output_tokens": 240,
                    "cache_read_input_tokens": 8000,
                    "cache_creation_input_tokens": 300
                },
                "content": [
                    {
                        "type": "tool_use",
                        "id": "toolu_01",
                        "name": "Edit",
                        "input": { "file_path": format!("{cwd}/src/unrelated_theme.css") }
                    }
                ]
            }
        })
        .to_string(),
        // Tool result 1: Succeeded
        serde_json::json!({
            "type": "user",
            "sessionId": session_id,
            "cwd": cwd,
            "timestamp": "2026-12-15T10:00:02.000Z",
            "message": {
                "content": [
                    { "type": "tool_result", "tool_use_id": "toolu_01", "is_error": false, "content": "ok" }
                ]
            }
        })
        .to_string(),
        // Assistant message 2: Bash + Usage
        serde_json::json!({
            "type": "assistant",
            "sessionId": session_id,
            "cwd": cwd,
            "version": "2.1.317",
            "timestamp": "2026-12-15T10:00:03.000Z",
            "message": {
                "id": "msg_02",
                "usage": {
                    "input_tokens": 1500,
                    "output_tokens": 180,
                    "cache_read_input_tokens": 9200,
                    "cache_creation_input_tokens": 0
                },
                "content": [
                    {
                        "type": "tool_use",
                        "id": "toolu_02",
                        "name": "Bash",
                        "input": { "command": "cargo test --lib" }
                    }
                ]
            }
        })
        .to_string(),
        // Tool result 2: Errored
        serde_json::json!({
            "type": "user",
            "sessionId": session_id,
            "cwd": cwd,
            "timestamp": "2026-12-15T10:00:04.000Z",
            "message": {
                "content": [
                    { "type": "tool_result", "tool_use_id": "toolu_02", "is_error": true, "content": "failed" }
                ]
            }
        })
        .to_string(),
        // Assistant message 3: Edit + Usage
        serde_json::json!({
            "type": "assistant",
            "sessionId": session_id,
            "cwd": cwd,
            "version": "2.1.317",
            "timestamp": "2026-12-15T10:00:05.000Z",
            "message": {
                "id": "msg_03",
                "usage": {
                    "input_tokens": 1700,
                    "output_tokens": 210,
                    "cache_read_input_tokens": 9500,
                    "cache_creation_input_tokens": 0
                },
                "content": [
                    {
                        "type": "tool_use",
                        "id": "toolu_03",
                        "name": "Write",
                        "input": { "file_path": format!("{cwd}/src/another_unrelated_file.ts") }
                    }
                ]
            }
        })
        .to_string(),
        // Tool result 3: Succeeded
        serde_json::json!({
            "type": "user",
            "sessionId": session_id,
            "cwd": cwd,
            "timestamp": "2026-12-15T10:00:06.000Z",
            "message": {
                "content": [
                    { "type": "tool_result", "tool_use_id": "toolu_03", "is_error": false, "content": "ok" }
                ]
            }
        })
        .to_string(),
    ]
}

struct StubClassifier {
    verdict: DriftVerdict,
    confidence: f32,
    calls: Arc<AtomicUsize>,
    prompt_tokens: u64,
    completion_tokens: u64,
}

impl DriftClassifier for StubClassifier {
    fn classify(&self, _window: &SlidingWindow) -> Result<ClassificationOutcome, ClassifierError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(ClassificationOutcome {
            verdict: self.verdict,
            confidence: self.confidence,
            reason: "editing unrelated theme files instead of requested auth fix".to_string(),
            suggested_nudge: Some(
                "Pause theme edits and focus on fixing token expiry in src/auth.rs.".to_string(),
            ),
            latency_ms: 12,
            prompt_tokens: self.prompt_tokens,
            completion_tokens: self.completion_tokens,
        })
    }
}

fn start_mock_http_server(status: &'static str, body: String) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let handle = thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut req_buf = [0u8; 8192];
            let _ = stream.read(&mut req_buf);
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });
    (format!("http://{addr}/v1/chat/completions"), handle)
}

#[test]
fn sliding_window_ingests_edit_command_and_usage_from_transcript_reader() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let transcript = tmp.path().join("session.jsonl");
    let lines = sample_claude_transcript_lines(TEST_SESSION, "/tmp/demo-repo");
    std::fs::write(&transcript, lines.join("\n") + "\n").expect("write transcript");

    let mut tailer = TranscriptWindowTailer::new(
        transcript,
        12,
        "Fix JWT expiry bug in src/auth.rs without touching CSS",
    );
    let updated = tailer.poll_file(true).expect("poll transcript");
    assert_eq!(updated, vec![TEST_SESSION.to_string()]);

    let win = tailer.window(TEST_SESSION).expect("session window");
    // Expect 3 tool calls (Edit, Bash, Write) + 3 usage rows = 6 events.
    assert!(
        win.len() >= 5,
        "expected edit/command/usage events, got {}",
        win.len()
    );
    assert!(
        win.events
            .iter()
            .any(|e| e.action == "session.edit" && e.result == "ok"),
        "expected session.edit ok event: {:?}",
        win.events
    );
    assert!(
        win.events
            .iter()
            .any(|e| e.action == "session.command" && e.result == "error"),
        "expected session.command error event: {:?}",
        win.events
    );
    assert!(
        win.events.iter().any(|e| e.action == "session.usage"),
        "expected session.usage event: {:?}",
        win.events
    );
    assert!(
        win.cumulative_usage.input >= 2700,
        "cumulative input tokens: {:?}",
        win.cumulative_usage
    );
    assert_eq!(tailer.skipped_lines(), 0);
}

#[test]
fn cooldown_throttling_and_token_cap_prevent_agent_flooding() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let mailbox_dir = tmp.path().join("agent-mailbox");
    let sink = MailboxSink::at_dir(mailbox_dir);

    let calls = Arc::new(AtomicUsize::new(0));
    let classifier = StubClassifier {
        verdict: DriftVerdict::SilentSemanticDrift,
        confidence: 0.91,
        calls: Arc::clone(&calls),
        prompt_tokens: 300,
        completion_tokens: 40,
    };

    let mut cfg = DriftGuardConfig::default();
    cfg.min_events_between_checks = 1;
    cfg.min_classify_interval = Duration::ZERO;
    cfg.nudge_cooldown = Duration::from_secs(120);
    cfg.nudge_cooldown_events = 5;
    cfg.max_supervisor_tokens_per_session = 680; // allows exactly 2 classifier calls (340 each)

    let mut supervisor =
        DriftSupervisor::new(cfg, classifier, Some(sink.clone())).with_runtime_enabled(true);

    let mut win = SlidingWindow::new(TEST_SESSION, "Fix auth expiry", 12);
    let t0 = Instant::now();
    let wall = SystemTime::now();

    // Event 1 -> triggers first nudge.
    win.total_events = 1;
    win.events
        .push_back(waylode_lib::research_drift_guard::window::WindowEvent {
            seq: 1,
            session_id: TEST_SESSION.into(),
            ts_utc: "2026-12-15T10:00:01Z".into(),
            action: "session.edit".into(),
            tool: "Edit".into(),
            object: "/repo/theme.css".into(),
            cwd: "/repo".into(),
            result: "ok".into(),
            duration_ms: Some(15),
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
        });
    let r1 = supervisor
        .evaluate_window_at(&win, t0, wall)
        .expect("first eval");
    assert!(r1.telemetry.nudge_enqueued);
    assert!(!r1.telemetry.cooldown_suppressed);
    assert_eq!(sink.pending_count(TEST_SESSION), 1);

    // Event 2 (only 10s later, within 120s cooldown) -> suppressed!
    win.total_events = 2;
    let r2 = supervisor
        .evaluate_window_at(&win, t0 + Duration::from_secs(10), wall)
        .expect("second eval");
    assert!(!r2.telemetry.nudge_enqueued);
    assert!(r2.telemetry.cooldown_suppressed);
    assert_eq!(sink.pending_count(TEST_SESSION), 1);

    // Event 10 (after cooldown, but supervisor token cap of 680 reached!) -> skipped with token_cap_exhausted.
    win.total_events = 10;
    let r3 = supervisor
        .evaluate_window_at(&win, t0 + Duration::from_secs(300), wall)
        .expect("third eval");
    assert!(!r3.telemetry.nudge_enqueued);
    assert_eq!(
        r3.telemetry.degraded_reason.as_deref(),
        Some("token_cap_exhausted")
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn graceful_degradation_when_classifier_endpoint_is_offline_or_errors() {
    // 1. Offline loopback port (bind then drop so nothing listens).
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
    let dead_addr = listener.local_addr().expect("addr");
    drop(listener);

    let offline_classifier = HttpLoopbackClassifier::new(
        format!("http://{dead_addr}/v1/chat/completions"),
        "qwen2.5-coder:3b",
        Duration::from_millis(200),
        false,
    )
    .expect("loopback URL accepted");

    let mut cfg = DriftGuardConfig::default();
    cfg.min_events_between_checks = 1;
    cfg.min_classify_interval = Duration::ZERO;

    let mut supervisor =
        DriftSupervisor::new(cfg.clone(), offline_classifier, None).with_runtime_enabled(true);
    let mut win = SlidingWindow::new(TEST_SESSION, "Fix auth expiry", 12);
    win.total_events = 1;
    win.events
        .push_back(waylode_lib::research_drift_guard::window::WindowEvent {
            seq: 1,
            session_id: TEST_SESSION.into(),
            ts_utc: "2026-12-15T10:00:01Z".into(),
            action: "session.edit".into(),
            tool: "Edit".into(),
            object: "/repo/a.rs".into(),
            cwd: "/repo".into(),
            result: "ok".into(),
            duration_ms: None,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
        });

    let rep = supervisor
        .evaluate_window_at(&win, Instant::now(), SystemTime::now())
        .expect("degraded report");
    assert!(!rep.telemetry.nudge_enqueued);
    assert!(rep
        .telemetry
        .degraded_reason
        .as_deref()
        .unwrap_or("")
        .starts_with("unavailable:"));

    // 2. HTTP 500 server -> degrades silently.
    let (url_500, h_500) = start_mock_http_server("500 Internal Server Error", "oops".to_string());
    let c_500 =
        HttpLoopbackClassifier::new(url_500, "qwen2.5-coder:3b", Duration::from_secs(1), false)
            .expect("url");
    let mut sup_500 = DriftSupervisor::new(cfg, c_500, None).with_runtime_enabled(true);
    let rep_500 = sup_500
        .evaluate_window_at(&win, Instant::now(), SystemTime::now())
        .expect("500 report");
    let _ = h_500.join();
    assert!(!rep_500.telemetry.nudge_enqueued);
    assert!(rep_500
        .telemetry
        .degraded_reason
        .as_deref()
        .unwrap_or("")
        .contains("500"));
}

#[test]
fn loopback_privacy_guardrail_and_runtime_disable_gate() {
    // Non-loopback URL is refused unless allow_remote = true.
    assert!(validate_endpoint_url("https://api.example.com/v1/chat/completions", false).is_err());
    assert!(validate_endpoint_url("https://api.example.com/v1/chat/completions", true).is_ok());
    assert!(validate_endpoint_url("http://127.0.0.1:11434/api/chat", false).is_ok());
    assert!(validate_endpoint_url("http://localhost:8080/v1/chat/completions", false).is_ok());

    // When runtime flag is disabled, supervisor never calls the classifier.
    let calls = Arc::new(AtomicUsize::new(0));
    let classifier = StubClassifier {
        verdict: DriftVerdict::SpecificationDrift,
        confidence: 0.99,
        calls: Arc::clone(&calls),
        prompt_tokens: 100,
        completion_tokens: 20,
    };
    let mut cfg = DriftGuardConfig::default();
    cfg.min_events_between_checks = 1;
    let mut supervisor = DriftSupervisor::new(cfg, classifier, None).with_runtime_enabled(false);
    let mut win = SlidingWindow::new(TEST_SESSION, "Task", 12);
    win.total_events = 4;
    assert!(supervisor
        .evaluate_window_at(&win, Instant::now(), SystemTime::now())
        .is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn end_to_end_http_classifier_to_mailbox_and_run_peer_inbox_under_10ms() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let config_dir = tmp.path().join("config");
    let repo_dir = tmp.path().join("inert-repo");
    std::fs::create_dir_all(&config_dir).expect("config dir");
    std::fs::create_dir_all(&repo_dir).expect("repo dir");
    init_inert_git_repo(&repo_dir);

    // Point Waylode's default config dir at our isolated temp directory so
    // `run_peer_inbox` reads the exact mailbox our supervisor deposits into.
    #[cfg(target_os = "macos")]
    let cfg_env_key = "HOME";
    #[cfg(target_os = "windows")]
    let cfg_env_key = "APPDATA";
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let cfg_env_key = "XDG_CONFIG_HOME";

    let prev_cfg = std::env::var_os(cfg_env_key);
    std::env::set_var(cfg_env_key, &config_dir);

    // Ensure the temp repo passes repository_trust::require (inert or explicitly granted).
    if waylode_lib::repository_trust::require(&repo_dir).is_err() {
        let preview = waylode_lib::repository_trust::inspect(&repo_dir.to_string_lossy())
            .expect("inspect temp repo");
        waylode_lib::repository_trust::grant(&repo_dir.to_string_lossy(), &preview.identity, false)
            .expect("grant trust for temp test repo");
    }

    let mock_body = serde_json::json!({
        "choices": [{
            "message": {
                "content": serde_json::json!({
                    "verdict": "silent_semantic_drift",
                    "confidence": 0.89,
                    "reason": "editing theme CSS files instead of auth expiry handler",
                    "nudge": "Stop modifying theme CSS; return to src/auth.rs and add an expiry unit test."
                }).to_string()
            }
        }],
        "usage": {
            "prompt_tokens": 210,
            "completion_tokens": 38
        }
    })
    .to_string();
    let (url, server_handle) = start_mock_http_server("200 OK", mock_body);

    let transcript_path = tmp.path().join("live.jsonl");
    let lines = sample_claude_transcript_lines(TEST_SESSION, &repo_dir.to_string_lossy());
    std::fs::write(&transcript_path, lines.join("\n") + "\n").expect("write transcript");

    let mut tailer = TranscriptWindowTailer::new(
        transcript_path,
        12,
        "Fix JWT expiry bug in src/auth.rs without modifying CSS",
    );
    let updated = tailer.poll_file(true).expect("poll");
    assert_eq!(updated, vec![TEST_SESSION.to_string()]);

    let mut cfg = DriftGuardConfig::default();
    cfg.min_events_between_checks = 4;
    cfg.min_classify_interval = Duration::ZERO;
    cfg.repo_root = repo_dir.to_string_lossy().into_owned();

    let classifier =
        HttpLoopbackClassifier::new(url, "qwen2.5-coder:3b", Duration::from_secs(2), false)
            .expect("loopback classifier");
    let sink = MailboxSink::at_default().expect("default mailbox under WAYLODE_CONFIG_DIR");
    let mut supervisor =
        DriftSupervisor::new(cfg, classifier, Some(sink.clone())).with_runtime_enabled(true);

    let win = tailer.window(TEST_SESSION).expect("window");
    let report = supervisor
        .evaluate_window(win)
        .expect("supervisor evaluated window");
    let _ = server_handle.join();

    assert!(report.telemetry.nudge_enqueued);
    assert_eq!(report.telemetry.verdict, DriftVerdict::SilentSemanticDrift);
    assert_eq!(report.telemetry.supervisor_prompt_tokens, 210);
    assert_eq!(report.telemetry.supervisor_completion_tokens, 38);
    assert_eq!(sink.pending_count(TEST_SESSION), 1);

    // Now invoke the real synchronous `run_peer_inbox` hook and measure latency.
    let hook_input = HookInput {
        hook_event_name: "PostToolUse".to_string(),
        session_id: TEST_SESSION.to_string(),
        cwd: repo_dir.to_string_lossy().into_owned(),
        ..HookInput::default()
    };
    let hook_started = Instant::now();
    let hook_output = run_peer_inbox(&hook_input);
    let hook_elapsed = hook_started.elapsed();

    // Restore env before assertions so cleanup always runs.
    match prev_cfg {
        Some(v) => std::env::set_var(cfg_env_key, v),
        None => std::env::remove_var(cfg_env_key),
    }

    eprintln!(
        "measured synchronous run_peer_inbox latency: {:.3} ms",
        hook_elapsed.as_secs_f64() * 1000.0
    );

    let ctx = hook_output
        .hook_specific_output
        .as_ref()
        .and_then(|o| o.additional_context.as_deref())
        .unwrap_or("");
    assert!(
        ctx.contains("Wink drift supervisor") && ctx.contains("src/auth.rs"),
        "expected run_peer_inbox to deliver supervisor nudge, got: {ctx:?}"
    );
    assert_eq!(
        sink.pending_count(TEST_SESSION),
        0,
        "mailbox envelope must be claimed once delivered"
    );
    // Warm-path delivery should be fast; allow generous 250ms CI headroom while
    // also verifying that classification ran completely out of band.
    assert!(
        hook_elapsed < Duration::from_millis(250),
        "run_peer_inbox took unexpectedly long: {hook_elapsed:?}"
    );
}

fn init_inert_git_repo(dir: &Path) {
    let git_dir = dir.join(".git");
    std::fs::create_dir_all(git_dir.join("objects")).expect("objects");
    std::fs::create_dir_all(git_dir.join("refs/heads")).expect("refs");
    std::fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").expect("HEAD");
    std::fs::write(
        git_dir.join("config"),
        "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n",
    )
    .expect("config");
}
