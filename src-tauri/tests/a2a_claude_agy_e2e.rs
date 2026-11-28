//! End-to-end: a Claude Code session and an Antigravity (agy) session in one
//! repository find each other and talk, through the same binaries the hosts
//! run. Hook calls spawn the real `waylode-hook` with each host's native
//! stdin (Claude's snake_case, agy's camelCase protojson); tool calls spawn the
//! real `waylode-mcp`. Nothing registers a peer by hand: discovery must come
//! from the SessionStart hooks alone.

mod common;

use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tempfile::TempDir;
use waylode_lib::procguard::LockedSpawn;

const HOOK: &str = env!("CARGO_BIN_EXE_waylode-hook");
const MCP: &str = env!("CARGO_BIN_EXE_waylode-mcp");
const CLAUDE_SID: &str = "6f1d2c3b-4a59-4e7d-9c8b-0a1b2c3d4e5f";
const AGY_SID: &str = "ec33ebf9-0cba-4100-8142-c61503f6c587";

fn repo() -> TempDir {
    common::unmetered_spawns();
    let dir = tempfile::tempdir().expect("temp repo");
    common::run_git(dir.path(), &["init", "-q", "-b", "main"]);
    common::run_git(dir.path(), &["commit", "--allow-empty", "-q", "-m", "init"]);
    common::trust_repo(dir.path());
    dir
}

fn log_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").expect("HOME")).join("logs")
}

/// One `waylode-mcp call`: (exit code, parsed stdout, raw text).
fn call(tool: &str, args: &[(&str, String)]) -> (i32, Value, String) {
    let mut cmd = Command::new(MCP);
    cmd.arg("call").arg(tool);
    cmd.env(waylode_lib::logging::LOG_DIR_ENV, log_dir());
    for (k, v) in args {
        cmd.arg(format!("{k}={v}"));
    }
    cmd.arg("--write").arg("--compact");
    let out = cmd.output_locked().expect("spawn waylode-mcp");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let v = serde_json::from_str(stdout.trim()).unwrap_or(Value::Null);
    (
        out.status.code().unwrap_or(-1),
        v,
        format!("{stdout}{stderr}"),
    )
}

/// One hook invocation with `stdin` as the host would send it.
fn hook(args: &[&str], cwd: &Path, stdin: &Value) -> (i32, String) {
    let mut child = Command::new(HOOK)
        .args(args)
        .current_dir(cwd)
        .env(waylode_lib::logging::LOG_DIR_ENV, log_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn_locked()
        .expect("spawn waylode-hook");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(stdin.to_string().as_bytes())
        .expect("write hook stdin");
    let out = child.wait_with_output().expect("hook output");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.code().unwrap_or(-1), text)
}

fn claude_event(repo: &Path, event: &str) -> Value {
    json!({
        "hook_event_name": event,
        "session_id": CLAUDE_SID,
        "cwd": repo.to_str().unwrap(),
        "source": "startup",
        "prompt": "continue",
        "transcript_path": repo.join(".claude-transcript.jsonl").to_str().unwrap(),
    })
}

fn agy_event(repo: &Path, event: &str) -> Value {
    json!({
        "hookEventName": event,
        "conversationId": AGY_SID,
        "workspacePaths": [repo.to_str().unwrap()],
        "invocationNum": 1,
        "modelName": "auto",
    })
}

fn s(x: impl ToString) -> String {
    x.to_string()
}

fn peer_ids(repo: &str) -> Vec<String> {
    let (code, v, raw) = call("waylode_agent_peers", &[("repo_path", s(repo))]);
    assert_eq!(code, 0, "peers: {raw}");
    v["peers"]
        .as_array()
        .unwrap_or_else(|| panic!("peers array: {raw}"))
        .iter()
        .filter_map(|p| p["peer_id"].as_str().map(str::to_owned))
        .collect()
}

#[test]
fn claude_and_antigravity_discover_each_other_and_round_trip_a_thread() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    let repo = root.to_str().unwrap().to_owned();
    let claude_peer = format!("claude:{CLAUDE_SID}");
    let agy_peer = format!("agy:{AGY_SID}");

    // 1. Each host's SessionStart hook is the only registration.
    let (code, raw) = hook(&["peer-inbox"], &root, &claude_event(&root, "SessionStart"));
    assert_eq!(code, 0, "claude SessionStart: {raw}");
    let (code, raw) = hook(
        &["--host=agy", "peer-inbox"],
        &root,
        &agy_event(&root, "SessionStart"),
    );
    assert_eq!(code, 0, "agy SessionStart: {raw}");

    // 2. Each can see the other.
    let peers = peer_ids(&repo);
    assert!(
        peers.contains(&claude_peer),
        "claude peer missing: {peers:?}"
    );
    assert!(peers.contains(&agy_peer), "agy peer missing: {peers:?}");

    // 3. Claude asks Antigravity something.
    let (code, sent, raw) = call(
        "waylode_agent_send",
        &[
            ("repo_path", s(&repo)),
            ("from_peer", s(&claude_peer)),
            ("to_peer", s(&agy_peer)),
            ("kind", s("ask")),
            ("body", s("please review the parser split e2e-ask-7731")),
        ],
    );
    assert_eq!(code, 0, "send: {raw}");
    assert_eq!(sent["ok"], true, "send: {raw}");
    let ask_id = sent["msg_id"]
        .as_str()
        .unwrap_or_else(|| panic!("msg_id: {raw}"))
        .to_owned();

    // 4. Antigravity's next invocation boundary shows it, framed as untrusted.
    let (code, shown) = hook(
        &["--host=agy", "peer-inbox"],
        &root,
        &agy_event(&root, "PreInvocation"),
    );
    assert_eq!(code, 0, "agy PreInvocation: {shown}");
    assert!(
        shown.contains("e2e-ask-7731"),
        "agy never saw the ask: {shown}"
    );
    assert!(
        shown.contains("unverified_peer_agent"),
        "ask not framed as untrusted: {shown}"
    );
    assert!(shown.contains(&ask_id), "envelope lacks msg_id: {shown}");

    // A second boundary must not deliver it again.
    let (_, again) = hook(
        &["--host=agy", "peer-inbox"],
        &root,
        &agy_event(&root, "PostInvocation"),
    );
    assert!(!again.contains("e2e-ask-7731"), "delivered twice: {again}");

    // 5. Antigravity replies in-thread.
    let (code, reply, raw) = call(
        "waylode_agent_send",
        &[
            ("repo_path", s(&repo)),
            ("from_peer", s(&agy_peer)),
            ("to_peer", s(&claude_peer)),
            ("in_reply_to", s(&ask_id)),
            ("kind", s("reply")),
            ("body", s("split looks right e2e-reply-4410")),
        ],
    );
    assert_eq!(code, 0, "reply: {raw}");
    assert_eq!(reply["ok"], true, "reply: {raw}");
    assert_eq!(
        reply["thread_key"], sent["thread_key"],
        "reply left the thread: {raw}"
    );

    // 6. Claude's next prompt boundary shows the reply.
    let (code, shown) = hook(
        &["peer-inbox"],
        &root,
        &claude_event(&root, "UserPromptSubmit"),
    );
    assert_eq!(code, 0, "claude UserPromptSubmit: {shown}");
    assert!(
        shown.contains("e2e-reply-4410"),
        "claude never saw the reply: {shown}"
    );
}

fn git_out(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Test User")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test User")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output_locked()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn both_sessions_started(root: &Path) {
    let (code, raw) = hook(&["peer-inbox"], root, &claude_event(root, "SessionStart"));
    assert_eq!(code, 0, "claude SessionStart: {raw}");
    let (code, raw) = hook(
        &["--host=agy", "peer-inbox"],
        root,
        &agy_event(root, "SessionStart"),
    );
    assert_eq!(code, 0, "agy SessionStart: {raw}");
}

/// Claude hands uncommitted work to Antigravity by hash; Antigravity builds on
/// it and reports back; only a verified result from the addressee counts.
#[test]
fn claude_hands_uncommitted_work_to_antigravity_and_gets_a_verified_result() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    let repo = root.to_str().unwrap().to_owned();
    let claude_peer = format!("claude:{CLAUDE_SID}");
    let agy_peer = format!("agy:{AGY_SID}");
    std::fs::write(root.join("parser.rs"), "fn parse() {}\n").unwrap();
    git_out(&root, &["add", "parser.rs"]);
    git_out(&root, &["commit", "-q", "-m", "parser"]);
    both_sessions_started(&root);

    // Claude's work in progress: a tracked edit and a new file, uncommitted.
    std::fs::write(root.join("parser.rs"), "fn parse() { split(); }\n").unwrap();
    std::fs::write(root.join("split.rs"), "fn split() {}\n").unwrap();
    let status_before = git_out(&root, &["status", "--porcelain"]);
    let head_before = git_out(&root, &["rev-parse", "HEAD"]);

    let (code, handed, raw) = call(
        "waylode_agent_handoff",
        &[
            ("repo_path", s(&repo)),
            ("from_peer", s(&claude_peer)),
            ("to_peer", s(&agy_peer)),
            ("title", s("finish the parser split")),
            ("acceptance", s(r#"["split() is called from parse()"]"#)),
            ("files", s(r#"["split.rs"]"#)),
            ("include_uncommitted", s(true)),
        ],
    );
    assert_eq!(code, 0, "handoff: {raw}");
    assert_eq!(handed["ok"], true, "handoff: {raw}");
    let handoff_id = handed["handoff_id"].as_str().unwrap().to_owned();
    let work_oid = handed["work_oid"]
        .as_str()
        .unwrap_or_else(|| panic!("work_oid: {raw}"))
        .to_owned();
    assert_eq!(
        handed["base_oid"],
        head_before.as_str(),
        "base is not HEAD: {raw}"
    );
    // The sender's checkout is exactly as it was.
    assert_eq!(git_out(&root, &["status", "--porcelain"]), status_before);
    assert_eq!(git_out(&root, &["rev-parse", "HEAD"]), head_before);
    // The shared commit carries both changes.
    assert_eq!(
        git_out(&root, &["show", &format!("{work_oid}:split.rs")]),
        "fn split() {}"
    );
    assert!(git_out(&root, &["show", &format!("{work_oid}:parser.rs")]).contains("split()"));

    // Antigravity sees the handoff, addressed to itself.
    let (code, shown) = hook(
        &["--host=agy", "peer-inbox"],
        &root,
        &agy_event(&root, "PreInvocation"),
    );
    assert_eq!(code, 0, "agy PreInvocation: {shown}");
    assert!(
        shown.contains(&handoff_id),
        "agy never saw the handoff: {shown}"
    );
    assert!(
        shown.contains("to=") && shown.contains(&agy_peer),
        "envelope does not name the recipient: {shown}"
    );

    // Antigravity builds on the shared commit in its own worktree.
    let agy_wt = tempfile::tempdir().unwrap();
    let agy_dir = agy_wt.path().join("lane");
    git_out(
        &root,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "agy-parser",
            agy_dir.to_str().unwrap(),
            &work_oid,
        ],
    );
    std::fs::write(agy_dir.join("split.rs"), "pub fn split() {}\n").unwrap();
    git_out(&agy_dir, &["commit", "-q", "-am", "agy: finish split"]);
    let agy_head = git_out(&agy_dir, &["rev-parse", "HEAD"]);

    // Only the addressee may report; a third party is refused.
    let (_, forged, raw) = call(
        "waylode_agent_result",
        &[
            ("repo_path", s(&repo)),
            ("from_peer", s("codex:someone-else")),
            ("handoff_id", s(&handoff_id)),
            ("status", s("cancelled")),
            ("summary", s("not mine to cancel")),
        ],
    );
    assert_ne!(
        forged["ok"], true,
        "a non-addressee closed the handoff: {raw}"
    );

    // A done result on a commit that does not exist is refused.
    let (_, bogus, raw) = call(
        "waylode_agent_result",
        &[
            ("repo_path", s(&repo)),
            ("from_peer", s(&agy_peer)),
            ("handoff_id", s(&handoff_id)),
            ("status", s("done")),
            ("head_oid", s("0123456789abcdef0123456789abcdef01234567")),
            ("summary", s("trust me")),
        ],
    );
    assert_ne!(bogus["verified"], true, "an unknown head verified: {raw}");

    let (code, done, raw) = call(
        "waylode_agent_result",
        &[
            ("repo_path", s(&repo)),
            ("from_peer", s(&agy_peer)),
            ("handoff_id", s(&handoff_id)),
            ("status", s("done")),
            ("head_oid", s(&agy_head)),
            ("branch", s("agy-parser")),
            ("summary", s("split finished e2e-result-5521")),
            ("evidence", s(r#"["cargo test parser"]"#)),
        ],
    );
    assert_eq!(code, 0, "result: {raw}");
    assert_eq!(
        done["verified"], true,
        "a real descendant was not verified: {raw}"
    );

    // Claude's next prompt shows the verified result.
    let (code, shown) = hook(
        &["peer-inbox"],
        &root,
        &claude_event(&root, "UserPromptSubmit"),
    );
    assert_eq!(code, 0, "claude UserPromptSubmit: {shown}");
    assert!(
        shown.contains("e2e-result-5521"),
        "claude never saw the result: {shown}"
    );
}

/// The sender can ask what happened to a message, and an Antigravity Stop
/// claim is recorded as read by the agy peer, not by a Claude reader id.
#[test]
fn receipts_name_the_antigravity_reader_after_a_stop_claim_and_provider_fanout_skips_the_sender() {
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    let repo = root.to_str().unwrap().to_owned();
    let claude_peer = format!("claude:{CLAUDE_SID}");
    let agy_peer = format!("agy:{AGY_SID}");
    both_sessions_started(&root);

    let (code, sent, raw) = call(
        "waylode_agent_send",
        &[
            ("repo_path", s(&repo)),
            ("from_peer", s(&claude_peer)),
            ("to_peer", s("provider:agy")),
            ("body", s("fan-out e2e-fan-8812")),
        ],
    );
    assert_eq!(code, 0, "provider fan-out: {raw}");
    assert_eq!(sent["ok"], true, "provider fan-out: {raw}");
    let delivered = sent["delivered_count"].as_u64().unwrap_or(1);
    assert_eq!(
        delivered, 1,
        "fan-out should reach exactly the one agy peer: {raw}"
    );
    let msg_id = sent["msg_id"]
        .as_str()
        .or_else(|| sent["deliveries"][0]["msg_id"].as_str())
        .unwrap_or_else(|| panic!("msg_id: {raw}"))
        .to_owned();

    // Antigravity finishes a turn; its Stop hook claims the message.
    let mut stop = agy_event(&root, "Stop");
    stop["terminationReason"] = json!("NO_TOOL_CALL");
    let (code, out) = hook(&["--host=agy", "stop-or-notify"], &root, &stop);
    assert_eq!(code, 0, "agy Stop: {out}");
    assert!(
        out.contains("e2e-fan-8812"),
        "agy Stop did not continue with the message: {out}"
    );

    let (code, st, raw) = call(
        "waylode_agent_status",
        &[("repo_path", s(&repo)), ("msg_id", s(&msg_id))],
    );
    assert_eq!(code, 0, "status: {raw}");
    assert!(
        raw.contains(&agy_peer),
        "receipt does not name the agy reader: {raw}"
    );
    assert!(
        !raw.contains(&format!("claude:{AGY_SID}")),
        "agy claim recorded under a claude reader id: {raw}"
    );
    let _ = st;
}
