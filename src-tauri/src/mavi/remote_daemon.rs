//! Remote `manvi serve --listen` Unix-socket daemon transport and session driver
//! for Mavi.
//!
//! Instead of spawning a bare `ssh HOST -- 'claude ...'` process that dies
//! whenever a laptop sleeps or a VPN flaps, Mavi detects or bootstraps
//! `manvi serve --listen` on the remote host inside a private `0700` directory
//! and speaks its NDJSON protocol over either:
//! 1. A dedicated SSH Unix-socket forward (`ssh -N -L local.sock:remote.sock`
//!    with `ExitOnForwardFailure=yes`, no TCP ports), or
//! 2. A stdio-to-socket attach bridge (`ssh HOST -- 'exec sh -c "... manvi serve --attach ..."'`)
//!    when stream-local forwarding is disabled on the remote host.
//!
//! On a transient transport drop (e.g. SSH exit 255 or socket EOF), the driver
//! reconnects within [`super::ssh::SSH_RECONNECT_DELAYS`], queries
//! `serve.status` (calling `serve.takeover` if another client holds the
//! socket), and reattaches to the running `session_id` without spawning
//! `claude --resume` or clearing active turns / pending approvals.

use super::codex::BackendControl;
use super::session::{MaviBackend, Msg};
use super::ssh;
use super::wire::Decision;
use super::worktree::{Fingerprint, State};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

const BOOTSTRAP_DEADLINE: Duration = Duration::from_secs(20);
const MAX_BOOTSTRAP_OUTPUT: usize = 64 * 1024;
const TUNNEL_READY_DEADLINE: Duration = Duration::from_secs(5);
const POLL_ACTIVE_INTERVAL: Duration = Duration::from_millis(80);
const POLL_IDLE_INTERVAL: Duration = Duration::from_millis(250);
const PROTOCOL_VERSION: u64 = 1;

/// Outcome of probing/bootstrapping `manvi serve --listen` on a remote host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BootstrapResult {
    Ready { remote_sock: String },
    ManviMissing,
    Failed(String),
}

/// Configuration for launching a daemon-backed remote Mavi session.
#[derive(Clone)]
pub(crate) struct RemoteDaemonLaunch {
    pub host: String,
    pub dir: String,
    pub remote_sock: String,
    pub backend: MaviBackend,
    pub mode: String,
    pub model: Option<String>,
    pub resume: Option<String>,
}

/// Maps a Mavi backend onto the managed provider name used by `manvi serve`.
pub(crate) fn provider_name_for(backend: MaviBackend) -> &'static str {
    match backend {
        MaviBackend::Claude => "claude",
        MaviBackend::Codex => "codex",
        MaviBackend::Acp => "agy",
    }
}

/// Bootstraps (or detects an already-running) `manvi serve --listen` daemon on
/// `host` inside a private `0700` directory, returning the remote Unix socket
/// path. Returns [`BootstrapResult::ManviMissing`] when `manvi` is not on the
/// remote host's PATH.
pub(crate) fn bootstrap_remote_daemon(host: &str) -> BootstrapResult {
    if !ssh::valid_host(host) {
        return BootstrapResult::Failed("That is not a host name ssh accepts here.".into());
    }
    use crate::engine::process::{self, Incomplete};
    let Some(program) = process::find_external_tool("ssh") else {
        return BootstrapResult::Failed("ssh is not installed on this computer.".into());
    };
    let args = ssh::ssh_args(host, &ssh::remote_daemon_bootstrap_script());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let path_var = std::env::var_os("PATH");
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let mut cmd = process::build_capture_command(
        &program,
        &refs,
        None,
        &[],
        path_var.as_deref(),
        home.as_deref(),
    );
    ssh::confine_env(&mut cmd);
    let run = match process::run_bounded_capped(
        cmd,
        "ssh",
        BOOTSTRAP_DEADLINE,
        None,
        MAX_BOOTSTRAP_OUTPUT,
    ) {
        Ok(run) => run,
        Err(e) => return BootstrapResult::Failed(format!("Could not start ssh: {}", e.message())),
    };
    if matches!(run.incomplete, Some(Incomplete::Deadline { .. })) {
        return BootstrapResult::Failed("Timed out starting remote manvi daemon.".into());
    }
    if run.signal.is_none() && run.status_code == ssh::DAEMON_MISSING_EXIT {
        return BootstrapResult::ManviMissing;
    }
    let stdout = String::from_utf8_lossy(&run.stdout);
    if run.success {
        for line in stdout.lines() {
            if let Some(sock) = line.trim().strip_prefix(ssh::DAEMON_SOCK_PREFIX) {
                let sock = sock.trim();
                if ssh::valid_unix_socket_path(sock) {
                    return BootstrapResult::Ready {
                        remote_sock: sock.to_owned(),
                    };
                }
            }
        }
        return BootstrapResult::Failed(
            "Remote manvi daemon did not report a valid Unix socket path.".into(),
        );
    }
    let stderr = String::from_utf8_lossy(&run.stderr);
    let first = stderr
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("Failed to bootstrap remote manvi daemon.");
    BootstrapResult::Failed(first.chars().take(300).collect())
}

/// Abstract NDJSON line transport to a `manvi serve` daemon (SSH Unix-socket
/// tunnel, SSH `--attach` stdio bridge, or a direct local Unix socket in tests).
pub(crate) trait DaemonTransport: Send {
    fn write_line(&mut self, line: &str) -> Result<(), String>;
    fn read_line(&mut self) -> Result<Option<String>, String>;
    fn close_status(&mut self) -> (Option<i32>, Vec<String>);
}

pub(crate) type TransportConnector =
    Arc<dyn Fn() -> Result<Box<dyn DaemonTransport>, String> + Send + Sync>;

#[cfg(unix)]
struct SshTunnelGuard {
    child: Option<Child>,
    reg: Arc<crate::procguard::Registration>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    local_dir: PathBuf,
}

#[cfg(unix)]
impl SshTunnelGuard {
    fn close_status(&mut self) -> (Option<i32>, Vec<String>) {
        let code = if let Some(mut child) = self.child.take() {
            match child.try_wait() {
                Ok(Some(status)) => status.code(),
                _ => {
                    self.reg.kill_tree(&mut child);
                    child.wait().ok().and_then(|s| s.code())
                }
            }
        } else {
            None
        };
        let _ = std::fs::remove_dir_all(&self.local_dir);
        let tail = self
            .stderr_tail
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .cloned()
            .collect();
        (code, tail)
    }
}

#[cfg(unix)]
impl Drop for SshTunnelGuard {
    fn drop(&mut self) {
        let _ = self.close_status();
    }
}

/// NDJSON transport over a Unix-domain socket (optionally backed by an SSH
/// `-N -L` tunnel process).
#[cfg(unix)]
pub(crate) struct UnixSocketTransport {
    writer: std::os::unix::net::UnixStream,
    reader: BufReader<std::os::unix::net::UnixStream>,
    tunnel: Option<SshTunnelGuard>,
}

#[cfg(unix)]
impl UnixSocketTransport {
    #[cfg(test)]
    pub(crate) fn connect_direct(path: &std::path::Path) -> Result<Self, String> {
        let stream = std::os::unix::net::UnixStream::connect(path)
            .map_err(|e| format!("Could not connect to daemon socket: {e}"))?;
        let reader_stream = stream
            .try_clone()
            .map_err(|e| format!("Could not clone daemon socket: {e}"))?;
        Ok(Self {
            writer: stream,
            reader: BufReader::new(reader_stream),
            tunnel: None,
        })
    }

    fn connect_ssh_tunnel(host: &str, remote_sock: &str) -> Result<Self, String> {
        use std::os::unix::fs::PermissionsExt;
        let (program, path) = super::resolve("ssh")?;
        let local_dir = std::env::temp_dir().join(format!(
            "mavi-ssh-{}-{}",
            std::process::id(),
            super::session::now_ms()
        ));
        std::fs::create_dir_all(&local_dir)
            .map_err(|e| format!("Could not create local tunnel dir: {e}"))?;
        let _ = std::fs::set_permissions(&local_dir, std::fs::Permissions::from_mode(0o700));
        let local_sock = local_dir.join("s.sock");
        let local_sock_str = local_sock.to_string_lossy().into_owned();
        let args = ssh::ssh_tunnel_args(host, &local_sock_str, remote_sock)?;
        let mut command = super::ssh_command(&program, path);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let (mut child, reg) = crate::procguard::spawn(
            &mut command,
            "mavi ssh tunnel",
            crate::procguard::Ownership::Owned,
        )
        .map_err(|e| format!("Could not start ssh tunnel: {e}"))?;
        let reg = Arc::new(reg);
        let stderr_tail: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
        if let Some(stderr) = child.stderr.take() {
            let tail_ref = Arc::clone(&stderr_tail);
            let _ = crate::supervisor::spawn_one_of_many("mavi-tunnel-err", "mavi", move || {
                super::session::read_lines(stderr, |line| {
                    let mut q = tail_ref.lock().unwrap_or_else(|p| p.into_inner());
                    if q.len() >= 64 {
                        q.pop_front();
                    }
                    q.push_back(dc_redact::redact_secrets(&line));
                });
            });
        }
        let deadline = Instant::now() + TUNNEL_READY_DEADLINE;
        loop {
            if let Ok(stream) = std::os::unix::net::UnixStream::connect(&local_sock) {
                let reader_stream = stream
                    .try_clone()
                    .map_err(|e| format!("Could not clone tunnel socket: {e}"))?;
                return Ok(Self {
                    writer: stream,
                    reader: BufReader::new(reader_stream),
                    tunnel: Some(SshTunnelGuard {
                        child: Some(child),
                        reg,
                        stderr_tail,
                        local_dir,
                    }),
                });
            }
            if let Ok(Some(status)) = child.try_wait() {
                let _ = std::fs::remove_dir_all(&local_dir);
                let tail: Vec<String> = stderr_tail
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .iter()
                    .cloned()
                    .collect();
                let detail = tail.last().cloned().unwrap_or_else(|| format!("{status}"));
                return Err(format!("SSH Unix-socket tunnel exited early: {detail}"));
            }
            if Instant::now() >= deadline {
                reg.kill_tree(&mut child);
                let _ = child.wait();
                let _ = std::fs::remove_dir_all(&local_dir);
                return Err("Timed out waiting for SSH Unix-socket tunnel.".into());
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

#[cfg(unix)]
impl DaemonTransport for UnixSocketTransport {
    fn write_line(&mut self, line: &str) -> Result<(), String> {
        self.writer
            .write_all(line.as_bytes())
            .and_then(|()| self.writer.write_all(b"\n"))
            .and_then(|()| self.writer.flush())
            .map_err(|e| format!("daemon socket write failed: {e}"))
    }

    fn read_line(&mut self) -> Result<Option<String>, String> {
        let mut line = String::new();
        match self.reader.read_line(&mut line) {
            Ok(0) => Ok(None),
            Ok(_) => Ok(Some(line.trim_end_matches(['\r', '\n']).to_owned())),
            Err(e) => Err(format!("daemon socket read failed: {e}")),
        }
    }

    fn close_status(&mut self) -> (Option<i32>, Vec<String>) {
        let _ = self.writer.shutdown(std::net::Shutdown::Both);
        if let Some(tunnel) = self.tunnel.as_mut() {
            tunnel.close_status()
        } else {
            (None, Vec::new())
        }
    }
}

/// NDJSON transport over `ssh ... manvi serve --attach <remote_sock>` stdio.
struct StdioAttachTransport {
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    child: Option<Child>,
    reg: Arc<crate::procguard::Registration>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
}

impl StdioAttachTransport {
    fn connect_ssh_attach(host: &str, remote_sock: &str) -> Result<Self, String> {
        let (program, path) = super::resolve("ssh")?;
        let args = ssh::ssh_attach_args(host, remote_sock)?;
        let mut command = super::ssh_command(&program, path);
        command
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (mut child, reg) = crate::procguard::spawn(
            &mut command,
            "mavi ssh attach",
            crate::procguard::Ownership::Owned,
        )
        .map_err(|e| format!("Could not start ssh attach: {e}"))?;
        let stdin = child.stdin.take().ok_or("ssh attach has no stdin")?;
        let stdout = child.stdout.take().ok_or("ssh attach has no stdout")?;
        let stderr_tail: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
        if let Some(stderr) = child.stderr.take() {
            let tail_ref = Arc::clone(&stderr_tail);
            let _ = crate::supervisor::spawn_one_of_many("mavi-attach-err", "mavi", move || {
                super::session::read_lines(stderr, |line| {
                    let mut q = tail_ref.lock().unwrap_or_else(|p| p.into_inner());
                    if q.len() >= 64 {
                        q.pop_front();
                    }
                    q.push_back(dc_redact::redact_secrets(&line));
                });
            });
        }
        Ok(Self {
            stdin: Some(stdin),
            stdout: BufReader::new(stdout),
            child: Some(child),
            reg: Arc::new(reg),
            stderr_tail,
        })
    }
}

impl DaemonTransport for StdioAttachTransport {
    fn write_line(&mut self, line: &str) -> Result<(), String> {
        let stdin = self.stdin.as_mut().ok_or("ssh attach stdin closed")?;
        stdin
            .write_all(line.as_bytes())
            .and_then(|()| stdin.write_all(b"\n"))
            .and_then(|()| stdin.flush())
            .map_err(|e| format!("ssh attach write failed: {e}"))
    }

    fn read_line(&mut self) -> Result<Option<String>, String> {
        let mut line = String::new();
        match self.stdout.read_line(&mut line) {
            Ok(0) => Ok(None),
            Ok(_) => Ok(Some(line.trim_end_matches(['\r', '\n']).to_owned())),
            Err(e) => Err(format!("ssh attach read failed: {e}")),
        }
    }

    fn close_status(&mut self) -> (Option<i32>, Vec<String>) {
        self.stdin.take();
        let code = if let Some(mut child) = self.child.take() {
            match child.try_wait() {
                Ok(Some(status)) => status.code(),
                _ => {
                    self.reg.kill_tree(&mut child);
                    child.wait().ok().and_then(|s| s.code())
                }
            }
        } else {
            None
        };
        let tail = self
            .stderr_tail
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .cloned()
            .collect();
        (code, tail)
    }
}

impl Drop for StdioAttachTransport {
    fn drop(&mut self) {
        let _ = self.close_status();
    }
}

/// Connects to the remote `manvi serve` Unix socket, preferring an SSH
/// Unix-socket forward (`ssh -N -L`) and falling back to `manvi serve --attach`
/// over SSH stdio when stream-local forwarding is unavailable.
pub(crate) fn connect_ssh_daemon(
    host: &str,
    remote_sock: &str,
) -> Result<Box<dyn DaemonTransport>, String> {
    #[cfg(unix)]
    {
        if let Ok(tunnel) = UnixSocketTransport::connect_ssh_tunnel(host, remote_sock) {
            return Ok(Box::new(tunnel));
        }
    }
    let attach = StdioAttachTransport::connect_ssh_attach(host, remote_sock)?;
    Ok(Box::new(attach))
}

#[derive(Debug)]
enum RpcError {
    Transport(String),
    Protocol { code: String, message: String },
}

impl RpcError {
    fn into_message(self) -> String {
        match self {
            RpcError::Transport(m) => m,
            RpcError::Protocol { message, .. } => message,
        }
    }
}

struct DaemonRpc {
    transport: Box<dyn DaemonTransport>,
    next_id: u64,
}

impl DaemonRpc {
    fn new(transport: Box<dyn DaemonTransport>) -> Self {
        Self {
            transport,
            next_id: 1,
        }
    }

    fn call(&mut self, op: &str, params: Value) -> Result<Value, RpcError> {
        let id = format!("r{}", self.next_id);
        self.next_id += 1;
        let req = json!({
            "id": id,
            "op": op,
            "params": params,
        })
        .to_string();
        self.transport
            .write_line(&req)
            .map_err(RpcError::Transport)?;
        let raw = self
            .transport
            .read_line()
            .map_err(RpcError::Transport)?
            .ok_or_else(|| RpcError::Transport("daemon connection closed".into()))?;
        let resp: Value = serde_json::from_str(&raw)
            .map_err(|e| RpcError::Transport(format!("invalid daemon JSON response: {e}")))?;
        if resp.get("ok").and_then(Value::as_bool) == Some(true) {
            return Ok(resp.get("result").cloned().unwrap_or(Value::Null));
        }
        let code = resp
            .pointer("/error/code")
            .and_then(Value::as_str)
            .unwrap_or("E_UNKNOWN")
            .to_owned();
        let message = resp
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("daemon request failed")
            .to_owned();
        Err(RpcError::Protocol { code, message })
    }

    fn handshake(&mut self) -> Result<Value, RpcError> {
        match self.call("hello", json!({"protocol": PROTOCOL_VERSION})) {
            Ok(res) => Ok(res),
            Err(RpcError::Protocol { ref code, .. }) if code == "E_OCCUPIED" => {
                self.call("serve.takeover", json!({"force": true}))?;
                self.call("hello", json!({"protocol": PROTOCOL_VERSION}))
            }
            Err(err) => Err(err),
        }
    }

    fn status(&mut self) -> Result<Value, RpcError> {
        match self.call("serve.status", json!({})) {
            Ok(res) => Ok(res),
            Err(RpcError::Protocol { ref code, .. }) if code == "E_OCCUPIED" => {
                self.call("serve.takeover", json!({"force": true}))?;
                self.call("serve.status", json!({}))
            }
            Err(err) => Err(err),
        }
    }

    fn close_status(&mut self) -> (Option<i32>, Vec<String>) {
        self.transport.close_status()
    }
}

/// Checks whether `serve.status` lists `session_id` among live managed jobs.
fn status_has_session(status: &Value, session_id: &str) -> bool {
    status
        .get("jobs")
        .and_then(Value::as_array)
        .is_some_and(|jobs| {
            jobs.iter().any(|job| {
                job.get("session_id").and_then(Value::as_str) == Some(session_id)
                    || job.get("process_id").and_then(Value::as_str) == Some(session_id)
            })
        })
}

/// Converts a `work.mavi.fingerprint` result JSON into Mavi's [`Fingerprint`].
pub(crate) fn parse_daemon_fingerprint(result: &Value) -> Result<Option<Fingerprint>, String> {
    if result.get("repo").and_then(Value::as_bool) != Some(true) {
        return Ok(None);
    }
    let top = result
        .get("top")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim_end_matches('/');
    let partial = result
        .get("partial")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut paths = BTreeMap::new();
    if let Some(entries) = result.get("entries").and_then(Value::as_array) {
        for entry in entries {
            let Some(rel) = entry.get("path").and_then(Value::as_str) else {
                continue;
            };
            let code = entry
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("  ")
                .to_owned();
            let len = entry.get("size").and_then(Value::as_u64);
            let mtime_ns = entry
                .get("mtime_ns")
                .and_then(Value::as_i64)
                .and_then(|v| u128::try_from(v).ok());
            let key = if top.is_empty() || rel.starts_with('/') {
                rel.to_owned()
            } else {
                format!("{top}/{rel}")
            };
            paths.insert(
                key,
                State {
                    code,
                    len,
                    mtime_ns,
                },
            );
        }
    }
    Ok(Some(Fingerprint { paths, partial }))
}

/// Translates one `MaviEvent` from `work.mavi.poll` into zero or more Mavi
/// [`Msg`] items.
fn translate_mavi_event(event: &Value, seen_approvals: &mut HashSet<String>) -> Vec<Msg> {
    let mut out = Vec::new();
    let kind = event
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match kind {
        "raw" => {
            if let Some(raw) = event
                .get("raw")
                .or_else(|| event.get("text"))
                .and_then(Value::as_str)
            {
                out.push(Msg::Line(raw.to_owned()));
            }
        }
        "delta" | "text" => {
            if let Some(text) = event.get("text").and_then(Value::as_str) {
                out.push(Msg::Line(
                    json!({
                        "type": "stream_event",
                        "event": {
                            "type": "content_block_delta",
                            "delta": { "type": "text_delta", "text": text }
                        }
                    })
                    .to_string(),
                ));
            }
        }
        "assistant" => {
            if let Some(text) = event.get("text").and_then(Value::as_str) {
                out.push(Msg::Line(
                    json!({
                        "type": "assistant",
                        "message": {
                            "role": "assistant",
                            "content": [{ "type": "text", "text": text }]
                        }
                    })
                    .to_string(),
                ));
            }
        }
        "thinking" => {
            if let Some(text) = event.get("text").and_then(Value::as_str) {
                out.push(Msg::Line(
                    json!({
                        "type": "stream_event",
                        "event": {
                            "type": "content_block_delta",
                            "delta": { "type": "thinking_delta", "thinking": text }
                        }
                    })
                    .to_string(),
                ));
            }
        }
        "tool_use" | "tool_start" => {
            let id = event
                .get("tool_use_id")
                .or_else(|| event.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("tool");
            let name = event
                .get("tool")
                .or_else(|| event.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("Tool");
            let input = event.get("input").cloned().unwrap_or_else(|| json!({}));
            out.push(Msg::Line(
                json!({
                    "type": "assistant",
                    "message": {
                        "role": "assistant",
                        "content": [{
                            "type": "tool_use",
                            "id": id,
                            "name": name,
                            "input": input
                        }]
                    }
                })
                .to_string(),
            ));
        }
        "tool_result" => {
            let id = event
                .get("tool_use_id")
                .or_else(|| event.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("tool");
            let content = event
                .get("text")
                .or_else(|| event.get("output"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let is_error = event
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            out.push(Msg::Line(
                json!({
                    "type": "user",
                    "message": {
                        "role": "user",
                        "content": [{
                            "type": "tool_result",
                            "tool_use_id": id,
                            "is_error": is_error,
                            "content": content
                        }]
                    }
                })
                .to_string(),
            ));
        }
        "approval_request" => {
            if let Some(req_id) = event.get("request_id").and_then(Value::as_str) {
                if seen_approvals.insert(req_id.to_owned()) {
                    let tool = event.get("tool").and_then(Value::as_str).unwrap_or("Tool");
                    let input = event
                        .get("input")
                        .cloned()
                        .unwrap_or_else(|| {
                            json!({
                                "command": event.get("command").and_then(Value::as_str).unwrap_or_default(),
                                "reason": event.get("reason").and_then(Value::as_str).unwrap_or_default(),
                            })
                        });
                    out.push(Msg::Line(
                        json!({
                            "type": "control_request",
                            "request_id": req_id,
                            "request": {
                                "subtype": "can_use_tool",
                                "tool_name": tool,
                                "input": input,
                                "tool_use_id": req_id,
                            }
                        })
                        .to_string(),
                    ));
                }
            }
        }
        "turn_end" | "result" => {
            let is_error = event
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let subtype = event
                .get("subtype")
                .and_then(Value::as_str)
                .unwrap_or(if is_error {
                    "error_during_execution"
                } else {
                    "success"
                });
            let mut result = json!({
                "type": "result",
                "subtype": subtype,
                "is_error": is_error,
            });
            if let Some(cost) = event.get("total_cost_usd").and_then(Value::as_f64) {
                result["total_cost_usd"] = json!(cost);
            }
            out.push(Msg::Line(result.to_string()));
        }
        "stderr" => {
            if let Some(text) = event.get("text").and_then(Value::as_str) {
                out.push(Msg::Stderr(text.to_owned()));
            }
        }
        _ => {}
    }
    out
}

/// Emits any pending approvals returned by `work.mavi.poll` that have not yet
/// been delivered to `Session`.
fn emit_pending_approvals(
    poll: &Value,
    seen_approvals: &mut HashSet<String>,
    msg_tx: &mpsc::Sender<Msg>,
) {
    let Some(pending) = poll.get("pending").and_then(Value::as_array) else {
        return;
    };
    for req in pending {
        let Some(req_id) = req.get("request_id").and_then(Value::as_str) else {
            continue;
        };
        if !seen_approvals.insert(req_id.to_owned()) {
            continue;
        }
        let tool = req.get("tool").and_then(Value::as_str).unwrap_or("Tool");
        let input = req.get("input").cloned().unwrap_or_else(|| {
            json!({
                "command": req.get("command").and_then(Value::as_str).unwrap_or_default(),
                "reason": req.get("reason").and_then(Value::as_str).unwrap_or_default(),
            })
        });
        let _ = msg_tx.send(Msg::Line(
            json!({
                "type": "control_request",
                "request_id": req_id,
                "request": {
                    "subtype": "can_use_tool",
                    "tool_name": tool,
                    "input": input,
                    "tool_use_id": req_id,
                }
            })
            .to_string(),
        ));
    }
}

/// Spawns the remote daemon driver thread for a `manvi serve` SSH session.
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_remote_daemon_driver(
    launch: RemoteDaemonLaunch,
    connector: TransportConnector,
    reconnect_delays: Vec<Duration>,
    stopped: Arc<AtomicBool>,
    msg_tx: mpsc::Sender<Msg>,
    mut ctrl_rx: tokio::sync::mpsc::UnboundedReceiver<BackendControl>,
) -> Result<(), String> {
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);
    crate::supervisor::spawn_one_of_many("mavi-remote-daemon", "mavi", move || {
        let transport = match connector() {
            Ok(t) => t,
            Err(err) => {
                let _ = ready_tx.send(Err(err.clone()));
                let _ = msg_tx.send(Msg::Exit((err, false)));
                return;
            }
        };
        let mut rpc = DaemonRpc::new(transport);
        if let Err(err) = rpc.handshake() {
            let msg = err.into_message();
            let _ = ready_tx.send(Err(msg.clone()));
            let _ = msg_tx.send(Msg::Exit((msg, false)));
            return;
        }

        let mut start_params = json!({
            "provider": provider_name_for(launch.backend),
            "worktree": launch.dir,
            "mode": launch.mode,
        });
        if let Some(model) = launch.model.as_deref() {
            start_params["model"] = json!(model);
        }
        if let Some(resume) = launch.resume.as_deref() {
            start_params["resume"] = json!(resume);
        }
        let start_res = match rpc.call("work.mavi.start", start_params) {
            Ok(res) => res,
            Err(err) => {
                let msg = err.into_message();
                let _ = ready_tx.send(Err(msg.clone()));
                let _ = msg_tx.send(Msg::Exit((msg, false)));
                return;
            }
        };
        let Some(session_id) = start_res
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::to_owned)
        else {
            let msg = "Remote manvi daemon did not return a session_id.".to_owned();
            let _ = ready_tx.send(Err(msg.clone()));
            let _ = msg_tx.send(Msg::Exit((msg, false)));
            return;
        };

        let _ = ready_tx.send(Ok(()));

        // Emit synthetic init line so Session records conversation_id.
        let _ = msg_tx.send(Msg::Line(
            json!({
                "type": "system",
                "subtype": "init",
                "session_id": session_id,
                "cwd": launch.dir,
            })
            .to_string(),
        ));

        let mut cursor: u64 = 0;
        let mut seen_approvals: HashSet<String> = HashSet::new();
        let mut turn_active = false;
        let mut last_poll = Instant::now() - POLL_IDLE_INTERVAL;

        loop {
            if stopped.load(Ordering::Acquire) {
                let _ = rpc.call("work.mavi.stop", json!({"session_id": session_id}));
                let _ = msg_tx.send(Msg::Exit(("stopped".into(), true)));
                return;
            }

            // Drain any pending control messages from Session.
            let mut transport_err: Option<String> = None;
            while let Ok(ctrl) = ctrl_rx.try_recv() {
                match ctrl {
                    BackendControl::SendTurn { text } => {
                        turn_active = true;
                        if let Err(err) = rpc.call(
                            "work.mavi.send",
                            json!({"session_id": session_id, "text": text}),
                        ) {
                            match err {
                                RpcError::Transport(m) => {
                                    transport_err = Some(m);
                                    break;
                                }
                                RpcError::Protocol { message, .. } => {
                                    let _ = msg_tx.send(Msg::Stderr(message));
                                }
                            }
                        }
                    }
                    BackendControl::Answer {
                        request_id,
                        decision,
                    } => {
                        let decision_str = match decision {
                            Decision::Allow => "allow",
                            Decision::Deny => "deny",
                        };
                        if let Err(err) = rpc.call(
                            "work.mavi.answer",
                            json!({
                                "session_id": session_id,
                                "request_id": request_id,
                                "decision": decision_str,
                            }),
                        ) {
                            match err {
                                RpcError::Transport(m) => {
                                    transport_err = Some(m);
                                    break;
                                }
                                RpcError::Protocol { message, .. } => {
                                    let _ = msg_tx.send(Msg::Stderr(message));
                                }
                            }
                        }
                    }
                    BackendControl::Interrupt => {
                        if let Err(err) = rpc.call(
                            "work.mavi.interrupt",
                            json!({"session_id": session_id}),
                        ) {
                            if let RpcError::Transport(m) = err {
                                transport_err = Some(m);
                                break;
                            }
                        }
                    }
                    BackendControl::Fingerprint { reply } => {
                        match rpc.call("work.mavi.fingerprint", json!({"worktree": launch.dir})) {
                            Ok(val) => {
                                let _ = reply.send(parse_daemon_fingerprint(&val));
                            }
                            Err(RpcError::Transport(m)) => {
                                let _ = reply.send(Err(m.clone()));
                                transport_err = Some(m);
                                break;
                            }
                            Err(RpcError::Protocol { message, .. }) => {
                                let _ = reply.send(Err(message));
                            }
                        }
                    }
                    BackendControl::Stop => {
                        let _ = rpc.call("work.mavi.stop", json!({"session_id": session_id}));
                        let _ = msg_tx.send(Msg::Exit(("stopped".into(), true)));
                        return;
                    }
                }
            }

            // Poll daemon events on cadence when transport is healthy.
            let interval = if turn_active {
                POLL_ACTIVE_INTERVAL
            } else {
                POLL_IDLE_INTERVAL
            };
            if transport_err.is_none() && last_poll.elapsed() >= interval {
                last_poll = Instant::now();
                match rpc.call(
                    "work.mavi.poll",
                    json!({"session_id": session_id, "cursor": cursor}),
                ) {
                    Ok(poll) => {
                        if let Some(next) = poll.get("next_cursor").and_then(Value::as_u64) {
                            cursor = next;
                        }
                        if let Some(events) = poll.get("events").and_then(Value::as_array) {
                            for ev in events {
                                for msg in translate_mavi_event(ev, &mut seen_approvals) {
                                    if matches!(&msg, Msg::Line(l) if l.contains("\"type\":\"result\"")) {
                                        turn_active = false;
                                    }
                                    let _ = msg_tx.send(msg);
                                }
                            }
                        }
                        emit_pending_approvals(&poll, &mut seen_approvals, &msg_tx);
                        if poll.get("alive").and_then(Value::as_bool) == Some(false) {
                            let _ = msg_tx.send(Msg::Exit(("exited".into(), true)));
                            return;
                        }
                    }
                    Err(RpcError::Transport(m)) => {
                        transport_err = Some(m);
                    }
                    Err(RpcError::Protocol { code, message }) => {
                        if code == "E_NOT_FOUND" {
                            let _ = msg_tx.send(Msg::RemoteJobExited {
                                reason: message.clone(),
                            });
                            let _ = msg_tx.send(Msg::Exit((message, false)));
                            return;
                        }
                        let _ = msg_tx.send(Msg::Stderr(message));
                    }
                }
            }

            if let Some(err_reason) = transport_err {
                if stopped.load(Ordering::Acquire) {
                    let _ = msg_tx.send(Msg::Exit(("stopped".into(), true)));
                    return;
                }
                let (exit_code, stderr_tail) = rpc.close_status();
                let transient = exit_code.is_none()
                    || ssh::is_transient_ssh_disconnect(exit_code, &stderr_tail);
                if !transient || reconnect_delays.is_empty() {
                    let _ = msg_tx.send(Msg::Exit((err_reason, false)));
                    return;
                }
                let mut reattached = false;
                for (idx, delay) in reconnect_delays.iter().enumerate() {
                    let attempt = idx + 1;
                    let _ = msg_tx.send(Msg::Reconnecting {
                        attempt,
                        max: reconnect_delays.len(),
                    });
                    let sleep_until = Instant::now() + *delay;
                    while Instant::now() < sleep_until {
                        if stopped.load(Ordering::Acquire) {
                            let _ = msg_tx.send(Msg::Exit(("stopped".into(), true)));
                            return;
                        }
                        let left = sleep_until.saturating_duration_since(Instant::now());
                        std::thread::sleep(left.min(Duration::from_millis(25)));
                    }
                    let Ok(new_transport) = connector() else {
                        continue;
                    };
                    let mut new_rpc = DaemonRpc::new(new_transport);
                    if new_rpc.handshake().is_err() {
                        continue;
                    }
                    let Ok(status) = new_rpc.status() else {
                        continue;
                    };
                    if !status_has_session(&status, &session_id) {
                        let reason = "Remote manvi session exited while disconnected.".to_owned();
                        let _ = msg_tx.send(Msg::RemoteJobExited {
                            reason: reason.clone(),
                        });
                        let _ = msg_tx.send(Msg::Exit((reason, false)));
                        return;
                    }
                    rpc = new_rpc;
                    let _ = msg_tx.send(Msg::Reconnected { attempt });
                    last_poll = Instant::now() - POLL_IDLE_INTERVAL;
                    reattached = true;
                    break;
                }
                if !reattached {
                    let _ = msg_tx.send(Msg::Exit((
                        format!("SSH daemon reconnect failed: {err_reason}"),
                        false,
                    )));
                    return;
                }
                continue;
            }

            std::thread::sleep(Duration::from_millis(15));
        }
    })
    .map_err(|e| e.to_string())?;

    ready_rx
        .recv()
        .map_err(|_| "Remote manvi daemon driver exited before startup completed.".to_string())?
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::mavi::session::{MaviPhase, MaviTarget, Session};
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::AtomicUsize;

    struct MockDaemonState {
        start_calls: AtomicUsize,
        fingerprint_calls: AtomicUsize,
        answers: Mutex<Vec<(String, String)>>,
        session_alive: AtomicBool,
        drop_next_poll: AtomicBool,
        emit_approval_on_send: AtomicBool,
        turn_count: AtomicUsize,
        events: Mutex<Vec<Value>>,
        pending: Mutex<Vec<Value>>,
    }

    impl MockDaemonState {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                start_calls: AtomicUsize::new(0),
                fingerprint_calls: AtomicUsize::new(0),
                answers: Mutex::new(Vec::new()),
                session_alive: AtomicBool::new(true),
                drop_next_poll: AtomicBool::new(false),
                emit_approval_on_send: AtomicBool::new(false),
                turn_count: AtomicUsize::new(0),
                events: Mutex::new(Vec::new()),
                pending: Mutex::new(Vec::new()),
            })
        }
    }

    fn start_mock_daemon(state: Arc<MockDaemonState>) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("serve.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();
        std::thread::spawn(move || {
            for conn in listener.incoming().flatten() {
                let st = Arc::clone(&state);
                std::thread::spawn(move || {
                    let mut writer = conn.try_clone().unwrap();
                    let reader = BufReader::new(conn);
                    for line in reader.lines().map_while(Result::ok) {
                        let Ok(req) = serde_json::from_str::<Value>(&line) else {
                            break;
                        };
                        let id = req.get("id").and_then(Value::as_str).unwrap_or("");
                        let op = req.get("op").and_then(Value::as_str).unwrap_or("");
                        let params = req.get("params").cloned().unwrap_or(json!({}));
                        let resp = match op {
                            "hello" => {
                                let proto =
                                    params.get("protocol").and_then(Value::as_u64).unwrap_or(0);
                                assert_eq!(proto, 1, "hello must send protocol: 1");
                                json!({"id": id, "ok": true, "result": {"protocol": 1}})
                            }
                            "serve.status" => {
                                let jobs = if st.session_alive.load(Ordering::Acquire) {
                                    json!([{
                                        "session_id": "mavi-remote-1",
                                        "process_id": "mavi-remote-1",
                                        "provider": "claude",
                                        "phase": "running"
                                    }])
                                } else {
                                    json!([])
                                };
                                json!({"id": id, "ok": true, "result": {"jobs": jobs}})
                            }
                            "work.mavi.start" => {
                                st.start_calls.fetch_add(1, Ordering::SeqCst);
                                json!({
                                    "id": id,
                                    "ok": true,
                                    "result": {"session_id": "mavi-remote-1"}
                                })
                            }
                            "work.mavi.send" => {
                                let turn = st.turn_count.fetch_add(1, Ordering::SeqCst) + 1;
                                let mut evs = st.events.lock().unwrap();
                                evs.push(json!({"kind": "delta", "text": format!("turn-{turn}")}));
                                if st.emit_approval_on_send.load(Ordering::Acquire) {
                                    let req_id = format!("req-{turn}");
                                    let approval = json!({
                                        "request_id": req_id,
                                        "tool": "Bash",
                                        "command": "echo hi",
                                        "reason": "needs confirmation"
                                    });
                                    st.pending.lock().unwrap().push(approval.clone());
                                    evs.push(json!({
                                        "kind": "approval_request",
                                        "request_id": req_id,
                                        "tool": "Bash",
                                        "command": "echo hi",
                                        "reason": "needs confirmation"
                                    }));
                                } else {
                                    evs.push(json!({
                                        "kind": "result",
                                        "subtype": "success",
                                        "is_error": false
                                    }));
                                }
                                json!({"id": id, "ok": true, "result": {"sent": true}})
                            }
                            "work.mavi.poll" => {
                                if st.drop_next_poll.swap(false, Ordering::SeqCst) {
                                    // Simulate sudden SSH transport disconnect.
                                    break;
                                }
                                let cursor =
                                    params.get("cursor").and_then(Value::as_u64).unwrap_or(0)
                                        as usize;
                                let evs = st.events.lock().unwrap();
                                let slice: Vec<Value> = evs.iter().skip(cursor).cloned().collect();
                                let next = evs.len();
                                let pending = st.pending.lock().unwrap().clone();
                                json!({
                                    "id": id,
                                    "ok": true,
                                    "result": {
                                        "events": slice,
                                        "next_cursor": next,
                                        "alive": st.session_alive.load(Ordering::Acquire),
                                        "pending": pending
                                    }
                                })
                            }
                            "work.mavi.answer" => {
                                let req_id = params
                                    .get("request_id")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_owned();
                                let decision = params
                                    .get("decision")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_owned();
                                st.answers.lock().unwrap().push((req_id.clone(), decision));
                                st.pending.lock().unwrap().retain(|p| {
                                    p.get("request_id").and_then(Value::as_str) != Some(&req_id)
                                });
                                st.events.lock().unwrap().push(json!({
                                    "kind": "result",
                                    "subtype": "success",
                                    "is_error": false
                                }));
                                json!({"id": id, "ok": true, "result": {"answered": true}})
                            }
                            "work.mavi.fingerprint" => {
                                let n = st.fingerprint_calls.fetch_add(1, Ordering::SeqCst) + 1;
                                json!({
                                    "id": id,
                                    "ok": true,
                                    "result": {
                                        "repo": true,
                                        "top": "/srv/app",
                                        "partial": false,
                                        "entries": [{
                                            "path": format!("file-{n}.txt"),
                                            "code": " M",
                                            "size": n * 10,
                                            "mtime_ns": n * 1000
                                        }]
                                    }
                                })
                            }
                            "work.mavi.stop" => {
                                st.session_alive.store(false, Ordering::Release);
                                json!({"id": id, "ok": true, "result": {"stopped": true}})
                            }
                            other => json!({
                                "id": id,
                                "ok": false,
                                "error": {"code": "E_UNSUPPORTED", "message": other}
                            }),
                        };
                        let _ = writeln!(writer, "{}", resp);
                        let _ = writer.flush();
                    }
                });
            }
        });
        (dir, sock_path)
    }

    fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if pred() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        pred()
    }

    #[test]
    fn transport_drop_during_active_turn_reattaches_without_marking_interrupted() {
        let state = MockDaemonState::new();
        let (_dir, sock_path) = start_mock_daemon(Arc::clone(&state));
        let emit: crate::mavi::session::Emit = Arc::new(|_, _| {});
        let sock_clone = sock_path.clone();
        let connector: TransportConnector = Arc::new(move || {
            UnixSocketTransport::connect_direct(&sock_clone)
                .map(|t| Box::new(t) as Box<dyn DaemonTransport>)
        });
        let launch = RemoteDaemonLaunch {
            host: "devbox".into(),
            dir: "/srv/app".into(),
            remote_sock: sock_path.to_string_lossy().into_owned(),
            backend: MaviBackend::Claude,
            mode: "ask".into(),
            model: None,
            resume: None,
        };
        let session = Session::spawn_remote_daemon_with(
            "mavi-test-1".into(),
            MaviTarget::Ssh {
                host: "devbox".into(),
                dir: "/srv/app".into(),
            },
            launch,
            connector,
            vec![Duration::from_millis(25), Duration::from_millis(25)],
            emit,
            None,
        )
        .expect("spawn remote daemon");

        // Trigger a transport drop on the next poll while sending a turn.
        state.drop_next_poll.store(true, Ordering::Release);
        session.send("fix bug").expect("send turn");

        assert!(
            wait_until(Duration::from_secs(3), || {
                let s = session.summary();
                s.phase == MaviPhase::Idle && s.last_turn.as_deref() == Some("ok")
            }),
            "expected turn to finish ok after reconnect; summary={:?}",
            session.summary()
        );
        // Never restarted the remote session; reattached to existing session_id.
        assert_eq!(state.start_calls.load(Ordering::SeqCst), 1);
        let (entries, _) = session.replay(0);
        assert!(entries.iter().any(|e| e.line.contains("mavi_reconnecting")));
        assert!(entries.iter().any(|e| e.line.contains("mavi_reconnected")));
        session.stop();
    }

    #[test]
    fn pending_approval_survives_transport_drop_and_is_answerable_after_reconnect() {
        let state = MockDaemonState::new();
        state.emit_approval_on_send.store(true, Ordering::Release);
        let (_dir, sock_path) = start_mock_daemon(Arc::clone(&state));
        let emit: crate::mavi::session::Emit = Arc::new(|_, _| {});
        let sock_clone = sock_path.clone();
        let connector: TransportConnector = Arc::new(move || {
            UnixSocketTransport::connect_direct(&sock_clone)
                .map(|t| Box::new(t) as Box<dyn DaemonTransport>)
        });
        let launch = RemoteDaemonLaunch {
            host: "devbox".into(),
            dir: "/srv/app".into(),
            remote_sock: sock_path.to_string_lossy().into_owned(),
            backend: MaviBackend::Codex,
            mode: "ask".into(),
            model: None,
            resume: None,
        };
        let session = Session::spawn_remote_daemon_with(
            "mavi-test-2".into(),
            MaviTarget::Ssh {
                host: "devbox".into(),
                dir: "/srv/app".into(),
            },
            launch,
            connector,
            vec![Duration::from_millis(25), Duration::from_millis(25)],
            emit,
            None,
        )
        .expect("spawn remote daemon");

        session.send("run command").expect("send turn");
        assert!(
            wait_until(Duration::from_secs(3), || {
                let s = session.summary();
                s.phase == MaviPhase::Approval && s.pending == 1
            }),
            "expected approval phase; summary={:?}",
            session.summary()
        );

        // Drop the transport while approval is pending and wait for reconnect.
        state.drop_next_poll.store(true, Ordering::Release);
        assert!(
            wait_until(Duration::from_secs(3), || {
                let (entries, _) = session.replay(0);
                entries.iter().any(|e| e.line.contains("mavi_reconnected"))
            }),
            "expected reconnect after transport drop"
        );

        // Approval must still be open and answerable!
        let mid = session.summary();
        assert_eq!(mid.phase, MaviPhase::Approval);
        assert_eq!(mid.pending, 1);
        assert_ne!(mid.last_turn.as_deref(), Some("interrupted"));

        session
            .answer("req-1", Decision::Allow, None)
            .expect("answer pending approval after reconnect");
        assert!(
            wait_until(Duration::from_secs(3), || {
                let s = session.summary();
                s.phase == MaviPhase::Idle && s.last_turn.as_deref() == Some("ok")
            }),
            "expected turn to complete ok after answering; summary={:?}",
            session.summary()
        );
        assert_eq!(
            state.answers.lock().unwrap().as_slice(),
            &[("req-1".to_string(), "allow".to_string())]
        );
        session.stop();
    }

    #[test]
    fn three_turn_session_uses_daemon_fingerprint_with_zero_standalone_ssh() {
        let state = MockDaemonState::new();
        let (_dir, sock_path) = start_mock_daemon(Arc::clone(&state));
        let emit: crate::mavi::session::Emit = Arc::new(|_, _| {});
        let sock_clone = sock_path.clone();
        let connector: TransportConnector = Arc::new(move || {
            UnixSocketTransport::connect_direct(&sock_clone)
                .map(|t| Box::new(t) as Box<dyn DaemonTransport>)
        });
        let launch = RemoteDaemonLaunch {
            host: "invalid-ssh-host-never-called".into(),
            dir: "/srv/app".into(),
            remote_sock: sock_path.to_string_lossy().into_owned(),
            backend: MaviBackend::Acp,
            mode: "edit".into(),
            model: None,
            resume: None,
        };
        let session = Session::spawn_remote_daemon_with(
            "mavi-test-3".into(),
            MaviTarget::Ssh {
                host: "invalid-ssh-host-never-called".into(),
                dir: "/srv/app".into(),
            },
            launch,
            connector,
            vec![Duration::from_millis(25)],
            emit,
            None,
        )
        .expect("spawn remote daemon");

        for turn in 1..=3 {
            session.send(&format!("turn {turn}")).expect("send turn");
            assert!(
                wait_until(Duration::from_secs(3), || {
                    let s = session.summary();
                    let (entries, _) = session.replay(0);
                    s.phase == MaviPhase::Idle
                        && entries
                            .iter()
                            .filter(|e| e.line.contains("mavi_turn_files"))
                            .count()
                            >= turn
                }),
                "turn {turn} did not finish with daemon fingerprint"
            );
        }
        // 3 turns * 2 fingerprints (baseline + closing) = 6 daemon RPCs, zero SSH spawns.
        assert_eq!(state.fingerprint_calls.load(Ordering::SeqCst), 6);
        session.stop();
    }

    #[test]
    fn serve_status_confirming_remote_job_exited_marks_active_turn_interrupted() {
        let state = MockDaemonState::new();
        state.emit_approval_on_send.store(true, Ordering::Release);
        let (_dir, sock_path) = start_mock_daemon(Arc::clone(&state));
        let emit: crate::mavi::session::Emit = Arc::new(|_, _| {});
        let sock_clone = sock_path.clone();
        let connector: TransportConnector = Arc::new(move || {
            UnixSocketTransport::connect_direct(&sock_clone)
                .map(|t| Box::new(t) as Box<dyn DaemonTransport>)
        });
        let launch = RemoteDaemonLaunch {
            host: "devbox".into(),
            dir: "/srv/app".into(),
            remote_sock: sock_path.to_string_lossy().into_owned(),
            backend: MaviBackend::Claude,
            mode: "ask".into(),
            model: None,
            resume: None,
        };
        let session = Session::spawn_remote_daemon_with(
            "mavi-test-4".into(),
            MaviTarget::Ssh {
                host: "devbox".into(),
                dir: "/srv/app".into(),
            },
            launch,
            connector,
            vec![Duration::from_millis(25)],
            emit,
            None,
        )
        .expect("spawn remote daemon");

        session.send("long task").expect("send turn");
        assert!(wait_until(Duration::from_secs(3), || {
            session.summary().phase == MaviPhase::Approval
        }));

        // Remote daemon job exits while transport drops.
        state.session_alive.store(false, Ordering::Release);
        state.drop_next_poll.store(true, Ordering::Release);

        assert!(
            wait_until(Duration::from_secs(3), || {
                session.summary().phase == MaviPhase::Ended
            }),
            "expected session to end once serve.status confirms remote job exited"
        );
        assert_eq!(session.summary().last_turn.as_deref(), Some("interrupted"));
    }
}
