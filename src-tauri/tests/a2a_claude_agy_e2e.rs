// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! End-to-end: a Claude Code session and an Antigravity (agy) session in one
//! repository find each other and talk, through the same binaries the hosts
//! run. Hook calls spawn the real `waylode-hook` with each host's native
//! stdin (Claude's snake_case, agy's camelCase protojson); tool calls spawn the
//! real `waylode-mcp`. Nothing registers a peer by hand: discovery must come
//! from the SessionStart hooks alone.
//!
//! Each session has a host process ([`Host`]) that its hooks and tool calls
//! run under, as Claude Code and Antigravity run theirs.

mod common;

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use tempfile::TempDir;
use waylode_lib::procguard::LockedSpawn;

const HOOK: &str = env!("CARGO_BIN_EXE_waylode-hook");
const MCP: &str = env!("CARGO_BIN_EXE_waylode-mcp");

/// The two session ids of one conversation between Claude and Antigravity.
///
/// Each test has its own pair. A session's mailbox is keyed by its id alone,
/// with no repository in the key, and the tests in this binary share one
/// hermetic home when they run as threads of one process (plain `cargo test`).
/// While all three used one pair, a hook in one test claimed what another test
/// had just sent, and that test's own hook then read `{}`.
#[derive(Clone, Copy)]
struct Sessions {
    claude: &'static str,
    agy: &'static str,
}

impl Sessions {
    const ROUND_TRIP: Self = Self {
        claude: "6f1d2c3b-4a59-4e7d-9c8b-0a1b2c3d4e5f",
        agy: "ec33ebf9-0cba-4100-8142-c61503f6c587",
    };
    const HANDOFF: Self = Self {
        claude: "7a2e3d4c-5b6a-4f8e-8d9c-1b2c3d4e5f60",
        agy: "fd44fc0a-1dcb-4211-9253-d72614a7d698",
    };
    const RECEIPTS: Self = Self {
        claude: "8b3f4e5d-6c7b-4a9f-9eab-2c3d4e5f6071",
        agy: "0e550d1b-2edc-4322-a364-e83725b8e7a9",
    };
    const WAKE: Self = Self {
        claude: "9c405f6e-7d8c-4bb0-8fbc-3d4e5f607182",
        agy: "1f661e2c-3fed-4433-b475-f94836c9f8ba",
    };
    const ALL: [Self; 4] = [Self::ROUND_TRIP, Self::HANDOFF, Self::RECEIPTS, Self::WAKE];

    fn claude_peer(self) -> String {
        format!("claude:{}", self.claude)
    }

    fn agy_peer(self) -> String {
        format!("agy:{}", self.agy)
    }
}

/// Set in a host process: it runs [`agent_host_mode`].
const HOST_ROLE: &str = "WAYLODE_TEST_E2E_AGENT_HOST";
/// How a host's answer starts, apart from the test harness's own output.
const HOST_REPLY: &str = "e2e-agent-host-reply ";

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

/// An agent host as the binaries see one: a process named as the host's CLI
/// (`claude`, `agy`), which the process scan classifies as that agent, alive
/// for the whole test, with every hook and tool call made for that session run
/// as its child.
///
/// That is what the sender check works from. A hook binds its peer to the agent
/// process above it, and a tool call proves which peer it may speak for by
/// walking up to its own agent process. With no agent above the test, a hook
/// binds both peers to the test binary itself and no tool call can prove it is
/// either of them, so every send is refused as a spoof. That is the case on CI
/// (run 46797642555); on a developer's machine the agent running the tests was
/// the process above both peers, and the tests passed there by accident.
///
/// The host is a copy of this test binary under the CLI's name, running
/// [`agent_host_mode`].
struct Host {
    child: Child,
    commands: Option<ChildStdin>,
    replies: BufReader<ChildStdout>,
    _exe: TempDir,
}

impl Host {
    fn start(cli: &str, cwd: &Path) -> Self {
        let dir = tempfile::tempdir().expect("a directory for the host");
        let exe = dir
            .path()
            .join(format!("{cli}{}", std::env::consts::EXE_SUFFIX));
        common::copy_program(std::env::current_exe().expect("this test binary"), &exe)
            .expect("copy this test binary as the host");
        let mut child = Command::new(&exe)
            .args([
                "agent_host_mode",
                "--exact",
                "--nocapture",
                "--test-threads=1",
            ])
            .current_dir(cwd)
            .env(HOST_ROLE, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn_locked()
            .expect("start the agent host");
        let commands = child.stdin.take();
        let replies = BufReader::new(child.stdout.take().expect("the host's stdout"));
        Self {
            child,
            commands,
            replies,
            _exe: dir,
        }
    }

    /// Runs `program` with `args` in `cwd` as this host's child, with `input`
    /// on its stdin: (exit code, stdout, stderr).
    fn run(
        &mut self,
        program: &str,
        args: &[String],
        cwd: &Path,
        input: &str,
    ) -> (i32, String, String) {
        self.run_with(program, args, cwd, input, &[])
    }

    /// [`Host::run`] with more environment for the child.
    fn run_with(
        &mut self,
        program: &str,
        args: &[String],
        cwd: &Path,
        input: &str,
        extra: &[(&str, &str)],
    ) -> (i32, String, String) {
        let logs = log_dir();
        let mut env = vec![(
            waylode_lib::logging::LOG_DIR_ENV,
            logs.to_str().expect("a UTF-8 path"),
        )];
        env.extend_from_slice(extra);
        let command = json!({
            "program": program,
            "args": args,
            "cwd": cwd.to_str().expect("a UTF-8 path"),
            "env": env,
            "stdin": input,
        });
        let commands = self.commands.as_mut().expect("the host's stdin");
        writeln!(commands, "{command}")
            .and_then(|()| commands.flush())
            .expect("send the host a command");
        let mut line = String::new();
        loop {
            line.clear();
            let read = self.replies.read_line(&mut line).expect("read the host");
            assert!(read > 0, "the agent host exited before answering");
            // The harness has already written `test agent_host_mode ... ` on this
            // line, so the answer is found after the marker, not at the start.
            if let Some((_, reply)) = line.trim_end().split_once(HOST_REPLY) {
                let reply: Value = serde_json::from_str(reply).expect("the host's answer");
                return (
                    i32::try_from(reply["code"].as_i64().expect("an exit code"))
                        .expect("an exit code"),
                    reply["stdout"].as_str().expect("stdout").to_owned(),
                    reply["stderr"].as_str().expect("stderr").to_owned(),
                );
            }
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        // Closing its stdin ends the host; the kill is for one that is stuck.
        drop(self.commands.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Not a test of its own: the body of a [`Host`], run in a copy of this test
/// binary. It runs each command it is sent as its own child and answers with
/// what the command did, until its stdin closes.
#[test]
fn agent_host_mode() {
    if std::env::var_os(HOST_ROLE).is_none() {
        return;
    }
    let mut out = std::io::stdout();
    for line in std::io::stdin().lock().lines() {
        let line = line.expect("read a command");
        let command: Value = serde_json::from_str(&line).expect("a command");
        let text = |v: &Value| v.as_str().expect("a string").to_owned();
        let mut cmd = Command::new(text(&command["program"]));
        cmd.args(command["args"].as_array().expect("args").iter().map(text))
            .current_dir(text(&command["cwd"]))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for pair in command["env"].as_array().expect("env") {
            cmd.env(text(&pair[0]), text(&pair[1]));
        }
        let mut child = cmd.spawn_locked().expect("spawn the host's command");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(text(&command["stdin"]).as_bytes())
            .expect("write the command's stdin");
        let done = child.wait_with_output().expect("the command's output");
        let reply = json!({
            "code": done.status.code().unwrap_or(-1),
            "stdout": String::from_utf8_lossy(&done.stdout),
            "stderr": String::from_utf8_lossy(&done.stderr),
        });
        writeln!(out, "{HOST_REPLY}{reply}")
            .and_then(|()| out.flush())
            .expect("answer the test");
    }
}

/// One `waylode-mcp call` from `host`: (exit code, parsed stdout, raw text).
fn call(host: &mut Host, tool: &str, args: &[(&str, String)]) -> (i32, Value, String) {
    let mut argv = vec!["call".to_owned(), tool.to_owned()];
    argv.extend(args.iter().map(|(k, v)| format!("{k}={v}")));
    argv.extend(["--write".to_owned(), "--compact".to_owned()]);
    let cwd = std::env::current_dir().expect("the test's directory");
    let (code, stdout, stderr) = host.run(MCP, &argv, &cwd, "");
    let v = serde_json::from_str(stdout.trim()).unwrap_or(Value::Null);
    (code, v, format!("{stdout}{stderr}"))
}

/// One hook invocation from `host` with `stdin` as the host would send it.
fn hook(host: &mut Host, args: &[&str], cwd: &Path, stdin: &Value) -> (i32, String) {
    let argv: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    let (code, stdout, stderr) = host.run(HOOK, &argv, cwd, &stdin.to_string());
    (code, format!("{stdout}{stderr}"))
}

fn claude_event(ids: Sessions, repo: &Path, event: &str) -> Value {
    json!({
        "hook_event_name": event,
        "session_id": ids.claude,
        "cwd": repo.to_str().unwrap(),
        "source": "startup",
        "prompt": "continue",
        "transcript_path": repo.join(".claude-transcript.jsonl").to_str().unwrap(),
    })
}

fn agy_event(ids: Sessions, repo: &Path, event: &str) -> Value {
    json!({
        "hookEventName": event,
        "conversationId": ids.agy,
        "workspacePaths": [repo.to_str().unwrap()],
        "invocationNum": 1,
        "modelName": "auto",
    })
}

fn s(x: impl ToString) -> String {
    x.to_string()
}

fn peer_ids(host: &mut Host, repo: &str) -> Vec<String> {
    let (code, v, raw) = call(host, "waylode_agent_peers", &[("repo_path", s(repo))]);
    assert_eq!(code, 0, "peers: {raw}");
    v["peers"]
        .as_array()
        .unwrap_or_else(|| panic!("peers array: {raw}"))
        .iter()
        .filter_map(|p| p["peer_id"].as_str().map(str::to_owned))
        .collect()
}

/// Two conversations with one session id share a mailbox wherever they share a
/// home, so a new test takes a new pair in [`Sessions::ALL`].
#[test]
fn every_conversation_has_its_own_session_ids() {
    let ids: Vec<&str> = Sessions::ALL
        .iter()
        .flat_map(|pair| [pair.claude, pair.agy])
        .collect();
    let distinct: std::collections::BTreeSet<&str> = ids.iter().copied().collect();
    assert_eq!(
        distinct.len(),
        ids.len(),
        "a session id is used twice: {ids:?}"
    );
}

#[test]
fn claude_and_antigravity_discover_each_other_and_round_trip_a_thread() {
    let ids = Sessions::ROUND_TRIP;
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    let repo = root.to_str().unwrap().to_owned();
    let mut claude = Host::start("claude", &root);
    let mut agy = Host::start("agy", &root);
    let claude_peer = ids.claude_peer();
    let agy_peer = ids.agy_peer();

    // 1. Each host's SessionStart hook is the only registration.
    let (code, raw) = hook(
        &mut claude,
        &["peer-inbox"],
        &root,
        &claude_event(ids, &root, "SessionStart"),
    );
    assert_eq!(code, 0, "claude SessionStart: {raw}");
    let (code, raw) = hook(
        &mut agy,
        &["--host=agy", "peer-inbox"],
        &root,
        &agy_event(ids, &root, "SessionStart"),
    );
    assert_eq!(code, 0, "agy SessionStart: {raw}");

    // 2. Each can see the other.
    let peers = peer_ids(&mut claude, &repo);
    assert!(
        peers.contains(&claude_peer),
        "claude peer missing: {peers:?}"
    );
    assert!(peers.contains(&agy_peer), "agy peer missing: {peers:?}");
    // Each is bound to its own live host, so every send below has to prove
    // which peer it speaks for: an exited peer would let any caller through.
    let (code, listed, raw) = call(
        &mut claude,
        "waylode_agent_peers",
        &[("repo_path", s(&repo))],
    );
    assert_eq!(code, 0, "peers: {raw}");
    for peer in [&claude_peer, &agy_peer] {
        let row = listed["peers"]
            .as_array()
            .and_then(|rows| rows.iter().find(|p| p["peer_id"] == peer.as_str()))
            .unwrap_or_else(|| panic!("{peer} missing: {raw}"));
        assert_eq!(row["liveness"], "live", "{peer} is not live: {raw}");
    }

    // 3. Claude asks Antigravity something.
    let (code, sent, raw) = call(
        &mut claude,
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
        &mut agy,
        &["--host=agy", "peer-inbox"],
        &root,
        &agy_event(ids, &root, "PreInvocation"),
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
        &mut agy,
        &["--host=agy", "peer-inbox"],
        &root,
        &agy_event(ids, &root, "PostInvocation"),
    );
    assert!(!again.contains("e2e-ask-7731"), "delivered twice: {again}");

    // 5. Antigravity replies in-thread.
    let (code, reply, raw) = call(
        &mut agy,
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
        &mut claude,
        &["peer-inbox"],
        &root,
        &claude_event(ids, &root, "UserPromptSubmit"),
    );
    assert_eq!(code, 0, "claude UserPromptSubmit: {shown}");
    assert!(
        shown.contains("e2e-reply-4410"),
        "claude never saw the reply: {shown}"
    );
}

/// A message reaches an agent that has already finished its turn. Claude Code
/// starts it again only for exit code 2, and shows it what is on stderr, so
/// both are checked on the binary itself.
#[test]
fn a_message_wakes_a_claude_session_that_has_stopped() {
    let ids = Sessions::WAKE;
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    let mut claude = Host::start("claude", &root);
    let mut agy = Host::start("agy", &root);
    both_sessions_started(ids, &mut claude, &mut agy, &root);
    let (code, sent, raw) = call(
        &mut agy,
        "waylode_agent_send",
        &[
            ("repo_path", s(root.to_str().unwrap())),
            ("from_peer", ids.agy_peer()),
            ("to_peer", ids.claude_peer()),
            ("kind", s("ask")),
            ("body", s("the build is red e2e-wake-5506")),
        ],
    );
    assert_eq!(code, 0, "send: {raw}");
    assert_eq!(sent["ok"], true, "send: {raw}");

    let stop = claude_event(ids, &root, "Stop").to_string();
    let mut stopped = || {
        claude.run_with(
            HOOK,
            &["deliver".to_owned()],
            &root,
            &stop,
            &[
                ("GITPULSE_SESSION_ID", "term-4-1"),
                ("WAYLODE_HOOK_DELIVER_WAIT_MS", "200"),
            ],
        )
    };
    let (code, stdout, stderr) = stopped();
    assert_eq!(code, 2, "only exit 2 wakes Claude Code: {stdout}{stderr}");
    assert!(stderr.contains("e2e-wake-5506"), "{stderr}");
    assert!(stderr.contains("unverified_peer_agent"), "{stderr}");
    assert_eq!(stdout, "", "stdout is not read on a wake");

    // Delivered once: the next stop has nothing to wake for.
    let (code, stdout, stderr) = stopped();
    assert_eq!(code, 0, "woken twice: {stdout}{stderr}");
    assert!(!stderr.contains("e2e-wake-5506"), "{stderr}");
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

fn both_sessions_started(ids: Sessions, claude: &mut Host, agy: &mut Host, root: &Path) {
    let (code, raw) = hook(
        claude,
        &["peer-inbox"],
        root,
        &claude_event(ids, root, "SessionStart"),
    );
    assert_eq!(code, 0, "claude SessionStart: {raw}");
    let (code, raw) = hook(
        agy,
        &["--host=agy", "peer-inbox"],
        root,
        &agy_event(ids, root, "SessionStart"),
    );
    assert_eq!(code, 0, "agy SessionStart: {raw}");
}

/// Claude hands uncommitted work to Antigravity by hash; Antigravity builds on
/// it and reports back; only a verified result from the addressee counts.
#[test]
fn claude_hands_uncommitted_work_to_antigravity_and_gets_a_verified_result() {
    let ids = Sessions::HANDOFF;
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    let repo = root.to_str().unwrap().to_owned();
    let mut claude = Host::start("claude", &root);
    let mut agy = Host::start("agy", &root);
    let claude_peer = ids.claude_peer();
    let agy_peer = ids.agy_peer();
    std::fs::write(root.join("parser.rs"), "fn parse() {}\n").unwrap();
    git_out(&root, &["add", "parser.rs"]);
    git_out(&root, &["commit", "-q", "-m", "parser"]);
    both_sessions_started(ids, &mut claude, &mut agy, &root);

    // Claude's work in progress: a tracked edit and a new file, uncommitted.
    std::fs::write(root.join("parser.rs"), "fn parse() { split(); }\n").unwrap();
    std::fs::write(root.join("split.rs"), "fn split() {}\n").unwrap();
    let status_before = git_out(&root, &["status", "--porcelain"]);
    let head_before = git_out(&root, &["rev-parse", "HEAD"]);

    let (code, handed, raw) = call(
        &mut claude,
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
        &mut agy,
        &["--host=agy", "peer-inbox"],
        &root,
        &agy_event(ids, &root, "PreInvocation"),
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
        &mut claude,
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
        &mut agy,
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
        &mut agy,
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
        &mut claude,
        &["peer-inbox"],
        &root,
        &claude_event(ids, &root, "UserPromptSubmit"),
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
    let ids = Sessions::RECEIPTS;
    let dir = repo();
    let root = dir.path().canonicalize().unwrap();
    let repo = root.to_str().unwrap().to_owned();
    let mut claude = Host::start("claude", &root);
    let mut agy = Host::start("agy", &root);
    let claude_peer = ids.claude_peer();
    let agy_peer = ids.agy_peer();
    both_sessions_started(ids, &mut claude, &mut agy, &root);

    let (code, sent, raw) = call(
        &mut claude,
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
    let mut stop = agy_event(ids, &root, "Stop");
    stop["terminationReason"] = json!("NO_TOOL_CALL");
    let (code, out) = hook(&mut agy, &["--host=agy", "stop-or-notify"], &root, &stop);
    assert_eq!(code, 0, "agy Stop: {out}");
    assert!(
        out.contains("e2e-fan-8812"),
        "agy Stop did not continue with the message: {out}"
    );

    let (code, st, raw) = call(
        &mut claude,
        "waylode_agent_status",
        &[("repo_path", s(&repo)), ("msg_id", s(&msg_id))],
    );
    assert_eq!(code, 0, "status: {raw}");
    assert!(
        raw.contains(&agy_peer),
        "receipt does not name the agy reader: {raw}"
    );
    assert!(
        !raw.contains(&format!("claude:{}", ids.agy)),
        "agy claim recorded under a claude reader id: {raw}"
    );
    let _ = st;
}
