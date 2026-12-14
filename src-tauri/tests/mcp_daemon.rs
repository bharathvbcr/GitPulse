//! End-to-end integration tests for the shared local `waylode-mcp` daemon and
//! thin single-threaded stdio shim.
#![cfg(unix)]

#[path = "../src/test_support/env.rs"]
mod hermetic_env;

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use waylode_lib::mcp::daemon::{DaemonAck, ShimHello, DAEMON_PROTOCOL_VERSION};
use waylode_lib::mcp::SessionContext;
use waylode_lib::procguard::LockedSpawn;

fn mcp_bin() -> &'static str {
    env!("CARGO_BIN_EXE_waylode-mcp")
}

fn modern_meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": { "name": "mcp-daemon-test", "version": "0" },
        "io.modelcontextprotocol/clientCapabilities": {}
    })
}

fn modern_request(id: u64, method: &str, mut params: Value) -> String {
    if !params.is_object() {
        params = json!({});
    }
    params
        .as_object_mut()
        .expect("object")
        .insert("_meta".into(), modern_meta());
    format!(
        "{}\n",
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        }))
        .expect("request")
    )
}

struct ShimProcess {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: Option<BufReader<ChildStdout>>,
}

impl ShimProcess {
    fn spawn(bin: &Path, socket: &Path, extra_env: &[(&str, &str)]) -> Self {
        let mut cmd = Command::new(bin);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .env("WAYLODE_MCP_SOCKET", socket)
            .env("WAYLODE_MCP_DAEMON_IDLE_MS", "5000")
            .env("WAYLODE_MCP_IDLE_POLL_MS", "100");
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn_locked().expect("spawn waylode-mcp");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        Self {
            child,
            stdin: Some(stdin),
            stdout: Some(stdout),
        }
    }

    fn send(&mut self, line: &str) {
        let stdin = self.stdin.as_mut().expect("stdin open");
        stdin.write_all(line.as_bytes()).expect("write stdin");
        stdin.flush().expect("flush stdin");
    }

    fn read_response(&mut self) -> Value {
        let stdout = self.stdout.as_mut().expect("stdout open");
        let mut line = String::new();
        let n = stdout.read_line(&mut line).expect("read stdout");
        assert!(n > 0, "unexpected EOF from shim stdout");
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("invalid JSON ({e}): {line:?}"))
    }

    fn close_and_wait(mut self) -> Option<i32> {
        drop(self.stdin.take());
        drop(self.stdout.take());
        self.child.wait().ok().and_then(|s| s.code())
    }
}

impl Drop for ShimProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn probe_daemon_pid(socket: &Path) -> u32 {
    let mut stream = UnixStream::connect(socket).expect("connect to daemon socket");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set read timeout");
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .expect("set write timeout");
    let hello = ShimHello {
        kind: "waylode_mcp_shim_hello".to_string(),
        protocol: DAEMON_PROTOCOL_VERSION,
        context: SessionContext::default(),
        call_budget_ms: 5000,
        write_timeout_ms: 5000,
        max_response_bytes: waylode_lib::mcp::MAX_FRAME_BYTES,
    };
    let mut line = serde_json::to_string(&hello).unwrap();
    line.push('\n');
    stream.write_all(line.as_bytes()).unwrap();
    let mut ack_line = String::new();
    BufReader::new(stream).read_line(&mut ack_line).unwrap();
    let ack: DaemonAck = serde_json::from_str(&ack_line).expect("parse DaemonAck");
    assert_eq!(ack.protocol, DAEMON_PROTOCOL_VERSION);
    ack.daemon_pid
}

#[cfg(target_os = "linux")]
fn os_thread_count(pid: u32) -> Option<usize> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Threads:") {
            return rest.trim().parse::<usize>().ok();
        }
    }
    None
}

fn process_alive(pid: u32) -> bool {
    let Ok(pid_i32) = i32::try_from(pid) else {
        return false;
    };
    unsafe { libc::kill(pid_i32, 0) == 0 }
}

#[test]
fn twenty_concurrent_shims_share_one_daemon_and_bound_os_threads() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sock_dir = dir.path().join("rt");
    let socket = sock_dir.join("mcp-v1.sock");

    // Launch 20 concurrent shims racing to auto-spawn and connect to one daemon.
    let mut shims: Vec<ShimProcess> = (0..20)
        .map(|_| ShimProcess::spawn(Path::new(mcp_bin()), &socket, &[]))
        .collect();

    for (i, shim) in shims.iter_mut().enumerate() {
        shim.send(&modern_request(i as u64 + 1, "server/discover", json!({})));
    }
    for (i, shim) in shims.iter_mut().enumerate() {
        let resp = shim.read_response();
        assert_eq!(resp["id"], json!(i as u64 + 1));
        assert_eq!(
            resp["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"], "waylode-mcp",
            "{resp}"
        );
    }

    // Verify strict owner-only permissions: 0700 dir and 0600 socket.
    let dir_mode = std::fs::metadata(&sock_dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700, "socket dir must be 0700");
    let sock_mode = std::fs::metadata(&socket).unwrap().permissions().mode() & 0o777;
    assert_eq!(sock_mode, 0o600, "socket must be 0600");

    let daemon_pid = probe_daemon_pid(&socket);
    assert!(daemon_pid > 1);
    // Re-probing confirms a single shared daemon owns the socket.
    assert_eq!(probe_daemon_pid(&socket), daemon_pid);

    #[cfg(target_os = "linux")]
    {
        let mut total_shim_threads = 0usize;
        for shim in &shims {
            let t = os_thread_count(shim.child.id()).expect("shim thread count");
            assert_eq!(t, 1, "each idle shim must use exactly 1 OS thread, got {t}");
            total_shim_threads += t;
        }
        let daemon_threads = os_thread_count(daemon_pid).expect("daemon thread count");
        assert!(
            daemon_threads <= 16,
            "daemon thread count must stay bounded, got {daemon_threads}"
        );
        assert!(
            total_shim_threads + daemon_threads <= 36,
            "20 shims + daemon must use <= 36 OS threads (got {})",
            total_shim_threads + daemon_threads
        );
    }

    for shim in shims {
        assert_eq!(shim.close_and_wait(), Some(0));
    }
}

#[test]
fn killing_or_closing_one_shim_does_not_affect_sibling_sessions() {
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = dir.path().join("mcp-v1.sock");

    let mut a = ShimProcess::spawn(Path::new(mcp_bin()), &socket, &[]);
    let mut b = ShimProcess::spawn(Path::new(mcp_bin()), &socket, &[]);
    let mut c = ShimProcess::spawn(Path::new(mcp_bin()), &socket, &[]);

    for (idx, s) in [&mut a, &mut b, &mut c].into_iter().enumerate() {
        s.send(&modern_request(
            idx as u64 + 1,
            "server/discover",
            json!({}),
        ));
        let resp = s.read_response();
        assert_eq!(resp["id"], json!(idx as u64 + 1));
    }
    let daemon_pid = probe_daemon_pid(&socket);

    // Abruptly kill shim A and cleanly close stdin on shim C.
    let _ = a.child.kill();
    let _ = a.child.wait();
    assert_eq!(c.close_and_wait(), Some(0));

    // Sibling shim B must remain healthy on the exact same daemon.
    b.send(&modern_request(99, "tools/list", json!({})));
    let resp = b.read_response();
    assert_eq!(resp["id"], json!(99));
    assert!(
        resp["result"]["tools"]
            .as_array()
            .is_some_and(|t| !t.is_empty()),
        "{resp}"
    );
    assert_eq!(probe_daemon_pid(&socket), daemon_pid);
    assert_eq!(b.close_and_wait(), Some(0));
}

#[test]
fn stalled_stdout_reader_drops_only_that_shim() {
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = dir.path().join("mcp-v1.sock");

    // Start healthy sibling first so daemon is up.
    let mut healthy = ShimProcess::spawn(Path::new(mcp_bin()), &socket, &[]);
    healthy.send(&modern_request(1, "server/discover", json!({})));
    assert_eq!(healthy.read_response()["id"], json!(1));
    let daemon_pid = probe_daemon_pid(&socket);

    // Start stalled shim with a short write timeout and NEVER read its stdout.
    let mut cmd = Command::new(mcp_bin());
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env("WAYLODE_MCP_SOCKET", &socket)
        .env("WAYLODE_MCP_WRITE_TIMEOUT_MS", "300")
        .env("WAYLODE_MCP_DAEMON_IDLE_MS", "5000");
    let mut stalled = cmd.spawn_locked().expect("spawn stalled shim");
    let mut stalled_stdin = stalled.stdin.take().expect("stalled stdin");
    let stalled_stdout = stalled.stdout.take().expect("stalled stdout");

    // Each tools/list response is ~160 KiB, so 2 responses overflow the 64 KiB OS pipe.
    let burst = format!(
        "{}{}",
        modern_request(10, "tools/list", json!({})),
        modern_request(11, "tools/list", json!({}))
    );
    stalled_stdin.write_all(burst.as_bytes()).unwrap();
    stalled_stdin.flush().unwrap();

    // Healthy sibling must continue answering promptly while stalled shim is wedged.
    healthy.send(&modern_request(2, "server/discover", json!({})));
    assert_eq!(healthy.read_response()["id"], json!(2));

    // Stalled shim must time out and exit 0 within a few seconds.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut exited = None;
    while Instant::now() < deadline {
        if let Ok(Some(status)) = stalled.try_wait() {
            exited = Some(status);
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = stalled.kill();
    let _ = stalled.wait();
    drop(stalled_stdin);
    drop(stalled_stdout);

    let status = exited.expect("stalled shim did not exit after write timeout");
    assert_eq!(
        status.code(),
        Some(0),
        "stalled shim exit status: {status:?}"
    );

    // Healthy sibling and shared daemon must still be alive and responsive.
    healthy.send(&modern_request(3, "tools/list", json!({})));
    let resp = healthy.read_response();
    assert_eq!(resp["id"], json!(3));
    assert!(resp["result"]["tools"].is_array());
    assert_eq!(probe_daemon_pid(&socket), daemon_pid);
    assert_eq!(healthy.close_and_wait(), Some(0));
}

#[test]
fn binary_replacement_launches_fresh_daemon_while_old_drains() {
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = dir.path().join("mcp-v1.sock");
    let bin_path = dir.path().join("waylode-mcp-copy");
    std::fs::copy(mcp_bin(), &bin_path).expect("copy binary");
    std::fs::set_permissions(&bin_path, std::fs::Permissions::from_mode(0o755))
        .expect("chmod copy");

    let mut old_shim = ShimProcess::spawn(&bin_path, &socket, &[]);
    old_shim.send(&modern_request(1, "server/discover", json!({})));
    assert_eq!(old_shim.read_response()["id"], json!(1));
    let old_daemon_pid = probe_daemon_pid(&socket);

    // Replace binary atomically on disk (new inode).
    let replacement = dir.path().join("waylode-mcp-new");
    std::fs::copy(mcp_bin(), &replacement).expect("copy replacement");
    std::fs::set_permissions(&replacement, std::fs::Permissions::from_mode(0o755))
        .expect("chmod replacement");
    std::fs::rename(&replacement, &bin_path).expect("rename over binary");

    // Wait for the old daemon to notice binary replacement and unlink its socket.
    let deadline = Instant::now() + Duration::from_secs(5);
    while socket.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }

    // Old shim closes cleanly.
    assert_eq!(old_shim.close_and_wait(), Some(0));

    // New shim must auto-spawn a fresh daemon with a new PID.
    let mut new_shim = ShimProcess::spawn(&bin_path, &socket, &[]);
    new_shim.send(&modern_request(2, "server/discover", json!({})));
    assert_eq!(new_shim.read_response()["id"], json!(2));
    let new_daemon_pid = probe_daemon_pid(&socket);
    assert_ne!(
        new_daemon_pid, old_daemon_pid,
        "binary replacement must spawn a fresh daemon PID"
    );
    assert_eq!(new_shim.close_and_wait(), Some(0));
}

#[test]
fn per_session_era_output_schema_and_env_flags_do_not_leak() {
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = dir.path().join("mcp-v1.sock");

    // Session A: Legacy era + WAYLODE_MCP_NO_DEVMAP=1.
    let mut legacy = ShimProcess::spawn(
        Path::new(mcp_bin()),
        &socket,
        &[("WAYLODE_MCP_NO_DEVMAP", "1")],
    );
    // Session B: Modern era + default devmap enabled.
    let mut modern = ShimProcess::spawn(Path::new(mcp_bin()), &socket, &[]);

    // Negotiate Legacy era on session A.
    legacy.send(&format!(
        "{}\n",
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "legacy-client", "version": "1" }
            }
        })
    ));
    let init_resp = legacy.read_response();
    assert_eq!(init_resp["result"]["protocolVersion"], "2025-11-25");

    // Query tools/list on both sessions sharing the same daemon.
    legacy.send(&format!(
        "{}\n",
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} })
    ));
    modern.send(&modern_request(3, "tools/list", json!({})));

    let legacy_tools = legacy.read_response()["result"]["tools"]
        .as_array()
        .expect("legacy tools array")
        .clone();
    let modern_tools = modern.read_response()["result"]["tools"]
        .as_array()
        .expect("modern tools array")
        .clone();

    assert!(
        !legacy_tools
            .iter()
            .any(|t| t["name"].as_str().is_some_and(|n| n.starts_with("devmap_"))),
        "WAYLODE_MCP_NO_DEVMAP=1 session must not receive devmap_* tools"
    );
    assert!(
        legacy_tools.iter().all(|t| t.get("outputSchema").is_none()),
        "Era::Legacy tools/list must omit outputSchema"
    );

    assert!(
        modern_tools
            .iter()
            .any(|t| t["name"].as_str().is_some_and(|n| n.starts_with("devmap_"))),
        "default modern sibling session must still receive devmap_* tools"
    );
    assert!(
        modern_tools
            .iter()
            .all(|t| t.get("outputSchema").is_some_and(Value::is_object)),
        "Era::Modern tools/list must include outputSchema"
    );

    assert_eq!(legacy.close_and_wait(), Some(0));
    assert_eq!(modern.close_and_wait(), Some(0));
}

#[test]
fn daemon_exits_after_idle_timeout_when_zero_shims_remain() {
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = dir.path().join("mcp-v1.sock");

    let mut shim = ShimProcess::spawn(
        Path::new(mcp_bin()),
        &socket,
        &[("WAYLODE_MCP_DAEMON_IDLE_MS", "300")],
    );
    shim.send(&modern_request(1, "server/discover", json!({})));
    assert_eq!(shim.read_response()["id"], json!(1));
    let daemon_pid = probe_daemon_pid(&socket);
    assert_eq!(shim.close_and_wait(), Some(0));

    let deadline = Instant::now() + Duration::from_secs(5);
    while process_alive(daemon_pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        !process_alive(daemon_pid),
        "idle daemon {daemon_pid} did not exit after idle timeout"
    );
    assert!(
        !socket.exists(),
        "idle daemon did not unlink its socket on exit"
    );
}

#[test]
fn standalone_env_bypasses_daemon_and_creates_no_socket() {
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = dir.path().join("should-not-exist.sock");

    let mut cmd = Command::new(mcp_bin());
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env("WAYLODE_MCP_STANDALONE", "1")
        .env("WAYLODE_MCP_SOCKET", &socket);
    let mut child = cmd.spawn_locked().expect("spawn standalone waylode-mcp");
    let mut stdin = child.stdin.take().unwrap();
    stdin
        .write_all(modern_request(1, "server/discover", json!({})).as_bytes())
        .unwrap();
    drop(stdin);

    let mut out = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut out)
        .unwrap();
    let status = child.wait().unwrap();
    assert_eq!(status.code(), Some(0));
    let resp: Value = serde_json::from_str(out.trim()).expect("valid JSON-RPC");
    assert_eq!(resp["id"], json!(1));
    assert!(
        !socket.exists(),
        "WAYLODE_MCP_STANDALONE=1 must not bind or create the daemon socket"
    );
}
