// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! End-to-end parity tests for the shared batch-landing coordinator
//! (`waylode_lib::engine::batch_land::coordinate_batch_land`) and headless
//! merge-train observability (`waylode_land_queue_status`,
//! `waylode-worktree land-status`, and `waylode-worktree land-batch --stream-events`).
//!
//! All tests run in non-GUI (`--no-default-features`) mode with isolated
//! per-test user profiles so they never touch the developer's real config.

use serde_json::{json, Value};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use waylode_lib::engine::land_queue::{
    LandQueueTrainEvent, NdjsonTrainEventSink, PostLandRestackMode, QueuedTrainEventSink,
    TrainEventSink,
};
use waylode_lib::mcp::{process_request, Era, JsonRpcRequest};
use waylode_lib::procguard::LockedSpawn;

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_waylode-worktree")
}

fn profile_env(home: &Path) -> [(&'static str, PathBuf); 5] {
    [
        ("HOME", home.to_path_buf()),
        ("APPDATA", home.join("AppData")),
        ("XDG_CONFIG_HOME", home.join(".config")),
        ("XDG_STATE_HOME", home.join(".local").join("state")),
        ("XDG_RUNTIME_DIR", home.join(".run")),
    ]
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(repo)
        .args(args)
        .output_locked()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed in {}: {}",
        repo.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_repo(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-b", "main"]);
    git(dir, &["config", "user.name", "Waylode Test"]);
    git(dir, &["config", "user.email", "test@waylode.local"]);
    fs::write(dir.join("README.md"), "base\n").unwrap();
    git(dir, &["add", "README.md"]);
    git(dir, &["commit", "-m", "initial commit"]);
}

fn commit_file(repo: &Path, rel: &str, content: &str, msg: &str) -> String {
    let full = repo.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(&full, content).unwrap();
    git(repo, &["add", rel]);
    git(repo, &["commit", "-m", msg]);
    git(repo, &["rev-parse", "HEAD"])
}

fn run_cli(home: &Path, args: &[&str]) -> Output {
    Command::new(bin_path())
        .args(args)
        .envs(profile_env(home))
        .env("GITPULSE_DEVMAP_BIN", home.join("devmap-absent"))
        .output_locked()
        .expect("spawn waylode-worktree")
}

/// Approves `repo` and optionally sets `post_land_restack` in an isolated
/// profile (`home`), using an `#[ignore]` subprocess helper so process-global
/// env vars never leak across tests.
fn setup_isolated_profile(repo: &Path, home: &Path, restack_mode: Option<&str>) {
    fs::create_dir_all(home).unwrap();
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", "setup_isolated_profile_helper", "--ignored"])
        .envs(profile_env(home))
        .env("WAYLODE_TEST_GRANT_REPO", repo);
    if let Some(mode) = restack_mode {
        cmd.env("WAYLODE_TEST_RESTACK_MODE", mode);
    }
    let out = cmd.output_locked().expect("spawn setup helper");
    assert!(
        out.status.success(),
        "setup_isolated_profile_helper failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
#[ignore = "subprocess helper invoked by setup_isolated_profile"]
fn setup_isolated_profile_helper() {
    let repo = std::env::var("WAYLODE_TEST_GRANT_REPO").expect("WAYLODE_TEST_GRANT_REPO");
    let view = waylode_lib::repository_trust::inspect(&repo).unwrap();
    waylode_lib::repository_trust::grant(&repo, &view.identity, true).unwrap();
    if let Ok(mode_str) = std::env::var("WAYLODE_TEST_RESTACK_MODE") {
        let mode = match mode_str.as_str() {
            "off" => PostLandRestackMode::Off,
            "suggest" => PostLandRestackMode::Suggest,
            "auto" => PostLandRestackMode::Auto,
            other => panic!("unexpected restack mode: {other}"),
        };
        waylode_lib::tool_config::save_post_land_restack(mode, &|_, _| true)
            .expect("save_post_land_restack");
    }
}

/// Invokes a single MCP `tools/call` inside an isolated `profile_env(home)`
/// subprocess and returns `(is_error, parsed_payload_or_text)`.
fn call_mcp_in_isolated_home(home: &Path, tool_name: &str, args: Value) -> (bool, Value) {
    fs::create_dir_all(home).unwrap();
    let out = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "mcp_call_subprocess_helper",
            "--ignored",
            "--nocapture",
        ])
        .envs(profile_env(home))
        .env("WAYLODE_TEST_MCP_TOOL", tool_name)
        .env("WAYLODE_TEST_MCP_ARGS", args.to_string())
        .output_locked()
        .expect("spawn mcp helper");
    assert!(
        out.status.success(),
        "mcp_call_subprocess_helper failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let marker = "WAYLODE_MCP_RESULT=";
    let line = stdout
        .lines()
        .find(|l| l.starts_with(marker))
        .unwrap_or_else(|| panic!("missing {marker} in helper stdout:\n{stdout}"));
    let envelope: Value = serde_json::from_str(&line[marker.len()..]).expect("parse mcp envelope");
    let is_error = envelope["is_error"].as_bool().unwrap_or(false);
    (is_error, envelope["payload"].clone())
}

#[test]
#[ignore = "subprocess helper invoked by call_mcp_in_isolated_home"]
fn mcp_call_subprocess_helper() {
    let tool = std::env::var("WAYLODE_TEST_MCP_TOOL").expect("WAYLODE_TEST_MCP_TOOL");
    let args_str = std::env::var("WAYLODE_TEST_MCP_ARGS").expect("WAYLODE_TEST_MCP_ARGS");
    let args: Value = serde_json::from_str(&args_str).expect("parse tool args");
    let req = JsonRpcRequest {
        jsonrpc: "2.0".to_string(),
        id: Some(json!(1)),
        method: "tools/call".to_string(),
        params: json!({
            "name": tool,
            "arguments": args,
        }),
    };
    let mut era = Era::Legacy;
    let resp = process_request(req, &mut era).expect("tools/call response");
    let envelope = if let Some(err) = resp.error {
        json!({
            "is_error": true,
            "payload": err,
        })
    } else {
        let result = resp.result.expect("result");
        let is_error = result["isError"].as_bool().unwrap_or(false);
        let text = result["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let payload = serde_json::from_str::<Value>(&text).unwrap_or_else(|_| Value::String(text));
        json!({
            "is_error": is_error,
            "payload": payload,
        })
    };
    println!("WAYLODE_MCP_RESULT={}", envelope);
}

fn assert_outcome_telemetry_fields(outcome: &Value) {
    for key in [
        "speculative_train_hits",
        "train_invalidations",
        "bisection_steps",
        "bisection_depth",
        "tree_verify_cache_hits",
        "cas_attempts",
    ] {
        assert!(
            outcome.get(key).and_then(Value::as_u64).is_some(),
            "outcome missing numeric telemetry field `{key}`: {outcome}"
        );
    }
    assert!(
        outcome.get("plan_batch_index").is_some(),
        "outcome missing `plan_batch_index`: {outcome}"
    );
    assert!(
        outcome.get("plan_degraded_reason").is_some(),
        "outcome missing `plan_degraded_reason`: {outcome}"
    );
    assert!(
        outcome.get("proposal_ref").is_some(),
        "outcome missing `proposal_ref`: {outcome}"
    );
}

#[test]
fn cli_land_batch_plans_suggests_a_restack_and_emits_telemetry() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    init_repo(&repo);

    // Build a stack: integration -> feat-a -> feat-b, plus independent feat-c on integration.
    git(&repo, &["checkout", "-b", "integration"]);
    git(&repo, &["checkout", "-b", "feat-a"]);
    commit_file(&repo, "a.txt", "alpha\n", "feat-a commit");

    git(&repo, &["checkout", "-b", "feat-b"]);
    let child_old_tip = commit_file(&repo, "b.txt", "beta\n", "feat-b commit");

    git(&repo, &["checkout", "integration"]);
    git(&repo, &["checkout", "-b", "feat-c"]);
    commit_file(&repo, "c.txt", "gamma\n", "feat-c commit");

    git(&repo, &["checkout", "integration"]);

    setup_isolated_profile(&repo, &home, Some("auto"));

    let out = run_cli(
        &home,
        &[
            "land-batch",
            "--repo",
            repo.to_str().unwrap(),
            "--target",
            "integration",
            "--branch",
            "feat-a",
            "--branch",
            "feat-c",
            "--json",
        ],
    );
    assert!(
        out.status.success(),
        "land-batch failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let body: Value = serde_json::from_slice(&out.stdout).expect("parse land-batch JSON");
    assert_eq!(body["ok"], json!(true), "body: {body}");
    assert_eq!(body["target_branch"], json!("integration"));
    assert_eq!(body["succeeded"], json!(2));
    assert_eq!(body["failed"], json!(0));
    assert!(
        body["plan_applied"].is_boolean(),
        "missing plan_applied: {body}"
    );
    assert!(
        body["effective_speculative_depth"].as_u64().unwrap_or(0) >= 1,
        "missing effective_speculative_depth: {body}"
    );
    // "auto" is the person's word about landings in the app. From here the stacked
    // child `feat-b` is named with where it goes, and stays where it is.
    assert_eq!(
        body["post_land_restack_mode"],
        json!("suggest"),
        "expected a suggestion at most: {body}"
    );
    assert_eq!(body["restack_id"], Value::Null, "{body}");
    let steps = body["restack_steps"]
        .as_array()
        .expect("restack_steps array");
    let child_step = steps
        .iter()
        .find(|s| s["branch"] == "feat-b")
        .unwrap_or_else(|| panic!("expected restack step for feat-b, got: {body}"));
    assert_eq!(
        child_step["status"],
        json!("suggested"),
        "step: {child_step}"
    );
    assert_eq!(
        git(&repo, &["rev-parse", "refs/heads/feat-b"]),
        child_old_tip,
        "a landing from the command line must not move feat-b"
    );

    // Every lane outcome must expose the full per-lane telemetry contract.
    let outcomes = body["outcomes"].as_array().expect("outcomes array");
    assert_eq!(outcomes.len(), 2);
    for outcome in outcomes {
        assert_eq!(outcome["ok"], json!(true));
        assert_outcome_telemetry_fields(outcome);
    }
}

#[test]
fn mcp_worktree_merge_batch_captures_stack_moves_nothing_and_respects_keep_landed() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");

    // --- Scenario A: where the child was cut is saved before branch deletion + backup ref ---
    let repo_a = tmp.path().join("repo-a");
    init_repo(&repo_a);
    git(&repo_a, &["checkout", "-b", "integration"]);
    git(&repo_a, &["checkout", "-b", "feat-parent"]);
    commit_file(&repo_a, "parent.txt", "parent\n", "parent commit");
    git(&repo_a, &["checkout", "-b", "feat-child"]);
    let child_old_tip = commit_file(&repo_a, "child.txt", "child\n", "child commit");
    // Advance `integration` with an independent commit so landing `feat-parent`
    // creates a new merge commit and restacking `feat-child` would rewrite its tip.
    git(&repo_a, &["checkout", "integration"]);
    commit_file(&repo_a, "upstream.txt", "upstream\n", "upstream commit");

    setup_isolated_profile(&repo_a, &home, Some("auto"));

    let (is_err, payload) = call_mcp_in_isolated_home(
        &home,
        "waylode_worktree_merge_batch",
        json!({
            "repo_path": repo_a.to_str().unwrap(),
            "target_branch": "integration",
            "remove_worktrees": true,
            "lanes": [
                {
                    "branch": "feat-parent",
                    "verify_in_scratch": false
                }
            ]
        }),
    );
    assert!(!is_err, "MCP merge_batch error: {payload}");
    assert_eq!(payload["ok"], json!(true), "payload: {payload}");
    assert_eq!(payload["landed_count"], json!(1));
    assert_eq!(payload["failed_count"], json!(0));
    assert_eq!(payload["post_land_restack_mode"], json!("suggest"));
    assert_eq!(payload["restack_id"], Value::Null, "payload: {payload}");
    assert!(
        payload["effective_speculative_depth"].as_u64().unwrap_or(0) >= 1,
        "payload: {payload}"
    );
    let steps = payload["restack_steps"]
        .as_array()
        .expect("restack_steps array");
    let child_step = steps
        .iter()
        .find(|s| s["branch"] == "feat-child")
        .unwrap_or_else(|| panic!("expected feat-child restack step: {payload}"));
    assert_eq!(child_step["status"], json!("suggested"));
    assert_eq!(
        git(&repo_a, &["rev-parse", "refs/heads/feat-child"]),
        child_old_tip,
        "a landing by an agent must not move feat-child"
    );
    let stacks = fs::read_to_string(repo_a.join(".git").join("gitpulse").join("stacks.json"))
        .expect("where feat-child was cut is saved");
    assert!(stacks.contains("feat-child"), "{stacks}");

    let outcome = &payload["outcomes"][0];
    assert_eq!(outcome["branch"], json!("feat-parent"));
    assert_eq!(outcome["status"], json!("landed"));
    assert_eq!(outcome["branch_deleted"], json!(true));
    assert!(
        outcome["backup_ref"]
            .as_str()
            .is_some_and(|r| r.starts_with("refs/")),
        "expected MCP backup_ref to be preserved: {outcome}"
    );
    assert_outcome_telemetry_fields(outcome);

    // --- Scenario B: keep_landed prevents branch deletion when fork point cannot be saved ---
    let repo_b = tmp.path().join("repo-b");
    init_repo(&repo_b);
    git(&repo_b, &["checkout", "-b", "integration"]);
    git(&repo_b, &["checkout", "-b", "feat-parent"]);
    commit_file(&repo_b, "parent.txt", "parent\n", "parent commit");
    git(&repo_b, &["checkout", "-b", "feat-child"]);
    commit_file(&repo_b, "child.txt", "child\n", "child commit");
    git(&repo_b, &["checkout", "integration"]);

    // Obstruct `<git-dir>/gitpulse/stacks.json` with a directory so
    // `post_land_restack::after_landing` cannot persist where `feat-child` was
    // cut, returning a non-fatal `keep_landed` reason that must block deleting
    // `feat-parent`.
    fs::create_dir_all(repo_b.join(".git").join("gitpulse").join("stacks.json")).unwrap();

    setup_isolated_profile(&repo_b, &home, Some("auto"));

    let (is_err_b, payload_b) = call_mcp_in_isolated_home(
        &home,
        "waylode_worktree_merge_batch",
        json!({
            "repo_path": repo_b.to_str().unwrap(),
            "target_branch": "integration",
            "remove_worktrees": true,
            "lanes": [
                {
                    "branch": "feat-parent",
                    "verify_in_scratch": false
                }
            ]
        }),
    );
    assert!(!is_err_b, "MCP merge_batch scenario B error: {payload_b}");
    assert_eq!(payload_b["ok"], json!(true), "payload_b: {payload_b}");
    assert_eq!(payload_b["landed_count"], json!(1));
    let outcome_b = &payload_b["outcomes"][0];
    assert_eq!(
        outcome_b["branch_deleted"],
        json!(false),
        "keep_landed must prevent deleting feat-parent: {payload_b}"
    );
    assert!(
        outcome_b["error"]
            .as_str()
            .is_some_and(|e| e.contains("kept, because")),
        "expected keep_landed reason in outcome error: {payload_b}"
    );
    // Confirm the branch ref still exists in git!
    let still_exists = Command::new("git")
        .current_dir(&repo_b)
        .args(["rev-parse", "--verify", "refs/heads/feat-parent"])
        .output_locked()
        .unwrap();
    assert!(
        still_exists.status.success(),
        "feat-parent ref should still exist when keep_landed is set"
    );
}

#[test]
fn headless_land_queue_status_mcp_and_cli() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    init_repo(&repo);

    // 1. CLI `land-status` works on an inert repo (no GUI required).
    let cli_out = run_cli(
        &home,
        &[
            "land-status",
            "--repo",
            repo.to_str().unwrap(),
            "--target",
            "main",
            "--json",
        ],
    );
    assert!(
        cli_out.status.success(),
        "land-status CLI failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&cli_out.stdout),
        String::from_utf8_lossy(&cli_out.stderr)
    );
    let cli_snap: Value = serde_json::from_slice(&cli_out.stdout).expect("parse land-status JSON");
    assert_eq!(cli_snap["target_branch"], json!("main"));
    assert!(cli_snap["effective_depth"].as_u64().unwrap_or(0) >= 1);
    assert!(cli_snap["post_land_restack_mode"].is_string());
    assert!(cli_snap["slots"].is_array());
    assert!(cli_snap["cas_attempts"].as_u64().is_some());

    // 2. MCP `waylode_land_queue_status` works on the same inert repo in headless mode.
    let (is_err, mcp_snap) = call_mcp_in_isolated_home(
        &home,
        "waylode_land_queue_status",
        json!({
            "repo_path": repo.to_str().unwrap(),
            "target_branch": "main"
        }),
    );
    assert!(!is_err, "MCP land_queue_status error: {mcp_snap}");
    assert_eq!(mcp_snap["target_branch"], json!("main"));
    assert!(mcp_snap["effective_depth"].as_u64().unwrap_or(0) >= 1);
    assert!(mcp_snap["post_land_restack_mode"].is_string());
    assert!(mcp_snap["slots"].is_array());
    assert!(mcp_snap["cas_attempts"].as_u64().is_some());

    // 3. Rejects flag-like target_branch.
    let (bad_target_err, _) = call_mcp_in_isolated_home(
        &home,
        "waylode_land_queue_status",
        json!({
            "repo_path": repo.to_str().unwrap(),
            "target_branch": "--upload-pack=evil"
        }),
    );
    assert!(
        bad_target_err,
        "expected flag-like target_branch to be rejected"
    );

    // 4. Rejects a hostile unapproved repo (core.fsmonitor set in .git/config).
    let hostile = tmp.path().join("hostile-repo");
    init_repo(&hostile);
    git(&hostile, &["config", "core.fsmonitor", "/bin/true"]);
    let (hostile_err, _) = call_mcp_in_isolated_home(
        &home,
        "waylode_land_queue_status",
        json!({
            "repo_path": hostile.to_str().unwrap(),
            "target_branch": "main"
        }),
    );
    assert!(
        hostile_err,
        "expected unapproved hostile repo to be refused by waylode_land_queue_status"
    );
}

struct SlowCaptureWriter {
    delay: Duration,
    buf: Arc<Mutex<Vec<u8>>>,
}

impl Write for SlowCaptureWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        std::thread::sleep(self.delay);
        self.buf.lock().unwrap().extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn cli_land_batch_stream_events_emits_ordered_ndjson_and_sink_is_non_blocking() {
    // Part 1: Unit verification of NdjsonTrainEventSink + QueuedTrainEventSink::close_and_drain
    // ensuring emit() does not block the caller on a slow writer and preserves FIFO order.
    let captured = Arc::new(Mutex::new(Vec::<u8>::new()));
    let slow_writer = SlowCaptureWriter {
        delay: Duration::from_millis(25),
        buf: Arc::clone(&captured),
    };
    let inner = Arc::new(NdjsonTrainEventSink::new(slow_writer));
    let queued = QueuedTrainEventSink::new(inner).expect("spawn queued event sink");

    let start = Instant::now();
    for i in 0..5u64 {
        queued.emit(LandQueueTrainEvent {
            repo_path: "/tmp/example".to_string(),
            repo_key: "/tmp/example/.git".to_string(),
            target_branch: "main".to_string(),
            transition: format!("event-{i}"),
            active: true,
            effective_depth: 1,
            configured_depth: 1,
            governor_clamp_reason: None,
            speculative_train_hits: 0,
            train_invalidations: 0,
            bisection_steps: 0,
            tree_verify_cache_hits: 0,
            cas_attempts: i as usize,
            slots: Vec::new(),
            timestamp_ms: 1_000 + i,
        });
    }
    let emit_elapsed = start.elapsed();
    // 5 events * 25ms * >=2 writes/event >= 250ms if synchronous; queued emit must return fast.
    assert!(
        emit_elapsed < Duration::from_millis(120),
        "QueuedTrainEventSink::emit blocked caller for {emit_elapsed:?}"
    );

    queued.close_and_drain();

    let raw = String::from_utf8(captured.lock().unwrap().clone()).unwrap();
    let lines: Vec<&str> = raw.lines().collect();
    assert_eq!(lines.len(), 5, "expected 5 NDJSON lines, got: {raw}");
    for (i, line) in lines.iter().enumerate() {
        let ev: Value = serde_json::from_str(line).expect("valid NDJSON line");
        assert_eq!(ev["timestamp_ms"], json!(1_000 + i as u64));
        assert_eq!(ev["transition"], json!(format!("event-{i}")));
    }

    // Part 2: End-to-end CLI `waylode-worktree land-batch --stream-events --json`
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    init_repo(&repo);
    git(&repo, &["checkout", "-b", "integration"]);
    git(&repo, &["checkout", "-b", "feat-stream"]);
    commit_file(&repo, "stream.txt", "stream\n", "stream commit");
    git(&repo, &["checkout", "integration"]);
    setup_isolated_profile(&repo, &home, Some("off"));

    let out = run_cli(
        &home,
        &[
            "land-batch",
            "--repo",
            repo.to_str().unwrap(),
            "--target",
            "integration",
            "--branch",
            "feat-stream",
            "--stream-events",
            "--json",
        ],
    );
    assert!(
        out.status.success(),
        "land-batch --stream-events failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    // stdout must remain clean JSON result.
    let result: Value = serde_json::from_slice(&out.stdout).expect("parse stdout JSON");
    assert_eq!(result["ok"], json!(true));
    assert_eq!(result["succeeded"], json!(1));

    // stderr must contain ordered, valid NDJSON LandQueueTrainEvent lines.
    let stderr_str = String::from_utf8_lossy(&out.stderr);
    let event_lines: Vec<&str> = stderr_str
        .lines()
        .filter(|l| !l.trim().is_empty())
        .collect();
    assert!(
        !event_lines.is_empty(),
        "expected at least one NDJSON train event on stderr"
    );
    let mut prev_ts = 0u64;
    for line in event_lines {
        let ev: Value = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("invalid NDJSON line on stderr ({e}): {line}"));
        assert_eq!(ev["target_branch"], json!("integration"), "event: {ev}");
        assert!(
            ev["transition"].is_string(),
            "event missing transition: {ev}"
        );
        let ts = ev["timestamp_ms"]
            .as_u64()
            .expect("event missing timestamp_ms");
        assert!(
            ts >= prev_ts,
            "NDJSON events out of timestamp order: {ts} < {prev_ts}"
        );
        prev_ts = ts;
    }
}
