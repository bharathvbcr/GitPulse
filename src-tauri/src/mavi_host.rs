//! Headless Mavi session supervisor for `wayloded --mavi-host`.
//!
//! Runs on a remote host (or locally in tests) without any GUI/Tauri
//! dependency. Binds a `0600` Unix domain socket inside a `0700` user
//! directory, verifies peer UID on every connection, and supervises detached
//! Claude, Codex, and ACP agent process groups so they outlive SSH disconnects.
//!
//! Each supervised session maintains:
//! - A bounded in-memory NDJSON replay ring with monotonic sequence numbers
//!   (`seq = 1, 2, ...`).
//! - A table of open permission requests (`control_request` / `can_use_tool`)
//!   that remain valid and answerable across disconnects.
//! - Live fan-out to attached `wayloded --mavi-attach <session_id> --after <seq>`
//!   clients over plain stdio.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Only permission modes permitted for remote supervised sessions.
pub const REMOTE_ALLOWED_MODES: [&str; 3] = ["inspect", "ask", "edit"];

/// Claude flag that must never be forwarded to a remote agent.
pub const ALLOW_BYPASS_SWITCH: &str = "--allow-dangerously-skip-permissions";

/// Socket filename inside the private `0700` host directory.
pub const SOCKET_NAME: &str = "mavi-host.sock";

/// Bounded in-memory replay ring limits per supervised session.
pub const RING_MAX_ENTRIES: usize = 20_000;
pub const RING_MAX_BYTES: usize = 24 * 1024 * 1024;
const MAX_PENDING_REQUESTS: usize = 64;
const MAX_LINE_BYTES: usize = 1024 * 1024;
const MAX_READ_LINE: usize = 32 * 1024 * 1024;
const MAX_SESSIONS: usize = 32;
const STOP_GRACE: Duration = Duration::from_secs(3);

/// Envelope type for sequenced NDJSON lines sent from `wayloded --mavi-attach`
/// to Mavi over SSH stdout.
pub const WIRE_EVENT_TYPE: &str = "mavi_host_event";
/// Envelope type signalling that the supervised remote agent exited (as
/// opposed to an SSH transport drop).
pub const WIRE_EXIT_TYPE: &str = "mavi_host_exit";
/// Control line sent by Mavi over SSH stdin to terminate the remote agent.
pub const WIRE_STOP_TYPE: &str = "mavi_host_stop";

/// Validates a supervised session identifier.
pub fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && !id.starts_with('-')
        && !id.starts_with('.')
}

/// Validates a remote permission mode against [`REMOTE_ALLOWED_MODES`].
pub fn validate_remote_mode(mode: &str) -> Result<String, String> {
    let trimmed = mode.trim();
    if REMOTE_ALLOWED_MODES.contains(&trimmed) {
        Ok(trimmed.to_owned())
    } else {
        Err(
            "Waylode's command gate does not run on this host, so a remote thread runs only as Plan only, Ask first or Edit files."
                .into(),
        )
    }
}

/// Specification for starting a supervised session inside `wayloded --mavi-host`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StartSessionSpec {
    pub session_id: String,
    /// `"claude"`, `"codex"`, or `"acp"`.
    pub backend: String,
    pub dir: String,
    pub mode: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub resume: Option<String>,
    /// Binary name or path (required for `"acp"`, optional override for `"claude"`/`"codex"`).
    #[serde(default)]
    pub binary: Option<String>,
    /// Extra CLI arguments (Claude structured flags or ACP launcher args).
    #[serde(default)]
    pub args: Vec<String>,
}

/// One sequenced NDJSON line stored in a session's replay ring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayEntry {
    pub seq: u64,
    pub line: String,
}

/// Bounded in-memory NDJSON replay ring + pending approval store.
#[derive(Debug, Default)]
pub struct ReplayBuffer {
    ring: VecDeque<ReplayEntry>,
    ring_bytes: usize,
    next_seq: u64,
    pending: HashMap<String, String>,
    exited: Option<(String, bool)>,
}

impl ReplayBuffer {
    pub fn new() -> Self {
        Self {
            ring: VecDeque::new(),
            ring_bytes: 0,
            next_seq: 1,
            pending: HashMap::new(),
            exited: None,
        }
    }

    /// Appends one NDJSON line, assigns the next monotonic sequence number,
    /// updates pending approval tracking, and enforces ring bounds.
    pub fn push_line(&mut self, line: String) -> ReplayEntry {
        let capped = if line.len() > MAX_LINE_BYTES {
            json!({
                "type": "mavi_truncated",
                "bytes": line.len(),
            })
            .to_string()
        } else {
            line
        };
        self.track_outgoing(&capped);
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        let entry = ReplayEntry { seq, line: capped };
        self.ring_bytes += entry.line.len();
        self.ring.push_back(entry.clone());
        while self.ring_bytes > RING_MAX_BYTES || self.ring.len() > RING_MAX_ENTRIES {
            match self.ring.pop_front() {
                Some(old) => self.ring_bytes = self.ring_bytes.saturating_sub(old.line.len()),
                None => break,
            }
        }
        entry
    }

    /// Updates pending permission tracking when the agent emits a line.
    fn track_outgoing(&mut self, line: &str) {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return;
        };
        match value.get("type").and_then(Value::as_str) {
            Some("control_request")
                if value.pointer("/request/subtype").and_then(Value::as_str)
                    == Some("can_use_tool") =>
            {
                if let Some(req_id) = value.get("request_id").and_then(Value::as_str) {
                    if !req_id.is_empty()
                        && req_id.len() <= 200
                        && self.pending.len() < MAX_PENDING_REQUESTS
                    {
                        self.pending.insert(req_id.to_owned(), line.to_owned());
                    }
                }
            }
            Some("result") => {
                self.pending.clear();
            }
            _ => {}
        }
    }

    /// Removes a pending permission request when the client sends a response.
    pub fn track_incoming(&mut self, line: &str) {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return;
        };
        match value.get("type").and_then(Value::as_str) {
            Some("control_response") => {
                if let Some(req_id) = value
                    .pointer("/response/request_id")
                    .and_then(Value::as_str)
                {
                    self.pending.remove(req_id);
                }
            }
            Some("control_request")
                if value.pointer("/request/subtype").and_then(Value::as_str)
                    == Some("interrupt") =>
            {
                self.pending.clear();
            }
            _ => {}
        }
    }

    /// Returns all buffered entries with `seq > after_seq`, in ascending order.
    pub fn entries_after(&self, after_seq: u64) -> Vec<ReplayEntry> {
        self.ring
            .iter()
            .filter(|e| e.seq > after_seq)
            .cloned()
            .collect()
    }

    /// Pending permission request IDs currently awaiting an answer.
    pub fn pending_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.pending.keys().cloned().collect();
        ids.sort();
        ids
    }

    /// Marks the supervised process as exited.
    pub fn set_exited(&mut self, exit: String, ok: bool) {
        self.pending.clear();
        self.exited = Some((exit, ok));
    }

    pub fn exited(&self) -> Option<&(String, bool)> {
        self.exited.as_ref()
    }
}

/// Formats one sequenced replay event envelope for the attach stream.
pub fn format_wire_event(seq: u64, line: &str) -> String {
    json!({
        "type": WIRE_EVENT_TYPE,
        "seq": seq,
        "line": line,
    })
    .to_string()
}

/// Formats the terminal exit envelope for the attach stream.
pub fn format_wire_exit(exit: &str, ok: bool) -> String {
    json!({
        "type": WIRE_EXIT_TYPE,
        "exit": exit,
        "ok": ok,
    })
    .to_string()
}

/// Formats the stop control line sent from Mavi to `wayloded --mavi-attach`.
pub fn format_wire_stop() -> String {
    json!({ "type": WIRE_STOP_TYPE }).to_string()
}

/// Parses a `mavi_host_event` or `mavi_host_exit` envelope from stdout.
#[derive(Debug, PartialEq, Eq)]
pub enum DecodedHostLine {
    Event { seq: u64, line: String },
    Exit { exit: String, ok: bool },
    Raw(String),
}

pub fn decode_host_line(raw: String) -> DecodedHostLine {
    if !raw.starts_with('{') || !raw.contains("mavi_host_") {
        return DecodedHostLine::Raw(raw);
    }
    let Ok(value) = serde_json::from_str::<Value>(&raw) else {
        return DecodedHostLine::Raw(raw);
    };
    match value.get("type").and_then(Value::as_str) {
        Some(WIRE_EVENT_TYPE) => {
            if let (Some(seq), Some(line)) = (
                value.get("seq").and_then(Value::as_u64),
                value.get("line").and_then(Value::as_str),
            ) {
                return DecodedHostLine::Event {
                    seq,
                    line: line.to_owned(),
                };
            }
        }
        Some(WIRE_EXIT_TYPE) => {
            let exit = value
                .get("exit")
                .and_then(Value::as_str)
                .unwrap_or("ended")
                .to_owned();
            let ok = value.get("ok").and_then(Value::as_bool).unwrap_or(false);
            return DecodedHostLine::Exit { exit, ok };
        }
        _ => {}
    }
    DecodedHostLine::Raw(raw)
}

/// Resolves the default directory for the `wayloded --mavi-host` Unix socket,
/// guaranteeing the socket path stays within the platform's `sun_path` limit.
#[cfg(unix)]
pub fn default_socket_dir() -> Result<PathBuf, String> {
    let limit = crate::local_socket::max_path_bytes();
    let fits = |dir: &Path| dir.join(SOCKET_NAME).as_os_str().len() <= limit;

    if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
        let candidate = PathBuf::from(runtime).join("wl-mavi");
        if fits(&candidate) {
            return Ok(candidate);
        }
    }
    if let Some(cfg) = crate::tool_config::default_config_dir() {
        let candidate = cfg.join("mavi-host");
        if fits(&candidate) {
            return Ok(candidate);
        }
    }
    let uid = current_euid();
    let fallback = PathBuf::from(format!("/tmp/wl-mavi-{uid}"));
    if fits(&fallback) {
        return Ok(fallback);
    }
    Err("Could not find a socket directory short enough for Unix domain sockets.".into())
}

#[cfg(not(unix))]
pub fn default_socket_dir() -> Result<PathBuf, String> {
    Err("wayloded --mavi-host is only supported on Unix hosts.".into())
}

#[cfg(unix)]
fn current_euid() -> u32 {
    // SAFETY: `geteuid` has no preconditions and always succeeds.
    unsafe { libc::geteuid() }
}

/// Internal RPC request sent over the `0600` local Unix socket between
/// `wayloded --mavi-start`/`--mavi-attach`/`--mavi-stop` and `wayloded --mavi-host`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum HostRpc {
    Ping,
    Start {
        spec: StartSessionSpec,
    },
    Attach {
        session_id: String,
        #[serde(default)]
        after_seq: u64,
    },
    Stop {
        session_id: String,
    },
}

#[derive(Debug, Serialize, Deserialize)]
struct RpcReply {
    ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pending: Vec<String>,
}

#[cfg(unix)]
mod unix_impl {
    use super::*;
    use crate::acp::protocol::{
        AcpPermissionDecision, ContentBlock, PermissionOptionKind, SessionUpdate,
        SessionUpdateNotification, StopReason,
    };
    use crate::acp::{AcpClient, AcpEvent, AcpLaunchConfig};
    use crate::remote::codex_app_server::{
        CodexAppServerClient, CodexApprovalPolicy, CodexApprovalRequest, CodexLaunchConfig,
        CodexNotification, CodexSandboxMode,
    };
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use waylode_protocol::wire::ApprovalDecisionKind;

    #[derive(Clone)]
    enum BroadcastEvent {
        Line(ReplayEntry),
        Exit { exit: String, ok: bool },
    }

    enum SessionInput {
        Line(String),
        Stop,
    }

    struct AttachState {
        backlog: Vec<ReplayEntry>,
        pending: Vec<String>,
        exited: Option<(String, bool)>,
        rx: Option<mpsc::Receiver<BroadcastEvent>>,
    }

    struct SupervisedSession {
        buffer: Mutex<ReplayBuffer>,
        subscribers: Mutex<Vec<mpsc::Sender<BroadcastEvent>>>,
        input_tx: Mutex<Option<mpsc::Sender<SessionInput>>>,
        child: Arc<Mutex<Option<Child>>>,
        registration: Arc<Mutex<Option<Arc<crate::procguard::Registration>>>>,
        stopped: Arc<AtomicBool>,
    }

    impl SupervisedSession {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                buffer: Mutex::new(ReplayBuffer::new()),
                subscribers: Mutex::new(Vec::new()),
                input_tx: Mutex::new(None),
                child: Arc::new(Mutex::new(None)),
                registration: Arc::new(Mutex::new(None)),
                stopped: Arc::new(AtomicBool::new(false)),
            })
        }

        fn emit_line(&self, line: String) {
            let entry = {
                let mut buf = self.buffer.lock().unwrap_or_else(|p| p.into_inner());
                buf.push_line(line)
            };
            let mut subs = self.subscribers.lock().unwrap_or_else(|p| p.into_inner());
            subs.retain(|tx| tx.send(BroadcastEvent::Line(entry.clone())).is_ok());
        }

        fn emit_stderr(&self, line: String) {
            let text: String = dc_redact::redact_secrets(&line)
                .chars()
                .take(2000)
                .collect();
            self.emit_line(json!({"type": "mavi_stderr", "text": text}).to_string());
        }

        fn mark_exited(&self, exit: String, ok: bool) {
            let effective_ok = ok || self.stopped.load(Ordering::Acquire);
            {
                let mut buf = self.buffer.lock().unwrap_or_else(|p| p.into_inner());
                buf.set_exited(exit.clone(), effective_ok);
            }
            self.input_tx
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take();
            let mut subs = self.subscribers.lock().unwrap_or_else(|p| p.into_inner());
            for tx in subs.drain(..) {
                let _ = tx.send(BroadcastEvent::Exit {
                    exit: exit.clone(),
                    ok: effective_ok,
                });
            }
        }

        fn attach(&self, after_seq: u64) -> AttachState {
            let buf = self.buffer.lock().unwrap_or_else(|p| p.into_inner());
            let mut subs = self.subscribers.lock().unwrap_or_else(|p| p.into_inner());
            let entries = buf.entries_after(after_seq);
            let pending = buf.pending_ids();
            if let Some(exited) = buf.exited().cloned() {
                return AttachState {
                    backlog: entries,
                    pending,
                    exited: Some(exited),
                    rx: None,
                };
            }
            let (tx, rx) = mpsc::channel();
            subs.push(tx);
            AttachState {
                backlog: entries,
                pending,
                exited: None,
                rx: Some(rx),
            }
        }

        fn send_input(&self, line: String) -> Result<(), String> {
            if is_stop_control(&line) {
                self.stop();
                return Ok(());
            }
            {
                let mut buf = self.buffer.lock().unwrap_or_else(|p| p.into_inner());
                buf.track_incoming(&line);
            }
            let guard = self.input_tx.lock().unwrap_or_else(|p| p.into_inner());
            match guard.as_ref() {
                Some(tx) => tx
                    .send(SessionInput::Line(line))
                    .map_err(|_| "The supervised session is no longer reading input.".into()),
                None => Err("The supervised session has ended.".into()),
            }
        }

        fn stop(&self) {
            if self.stopped.swap(true, Ordering::SeqCst) {
                return;
            }
            if let Some(tx) = self
                .input_tx
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take()
            {
                let _ = tx.send(SessionInput::Stop);
            }
            // Ask child process group politely with SIGTERM, then kill after grace.
            if let Some(child) = self
                .child
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .as_ref()
            {
                if let Ok(pgid) = i32::try_from(child.id()) {
                    let _ = crate::procguard::signal::signal_group(
                        pgid,
                        libc::SIGTERM,
                        crate::procguard::signal::Basis::Spawned,
                        "wayloded mavi agent",
                    );
                }
            }
            let child_arc = Arc::clone(&self.child);
            let reg_arc = Arc::clone(&self.registration);
            let _ = std::thread::Builder::new()
                .name("mavi-host-stop".into())
                .spawn(move || {
                    std::thread::sleep(STOP_GRACE);
                    let mut held = child_arc.lock().unwrap_or_else(|p| p.into_inner());
                    if let Some(child) = held.as_mut() {
                        if let Some(reg) =
                            reg_arc.lock().unwrap_or_else(|p| p.into_inner()).as_ref()
                        {
                            reg.kill_tree(child);
                        }
                    }
                });
        }
    }

    fn is_stop_control(line: &str) -> bool {
        serde_json::from_str::<Value>(line)
            .ok()
            .and_then(|v| v.get("type").and_then(Value::as_str).map(str::to_owned))
            .as_deref()
            == Some(WIRE_STOP_TYPE)
    }

    pub struct HostServer {
        sessions: Mutex<HashMap<String, Arc<SupervisedSession>>>,
    }

    impl HostServer {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                sessions: Mutex::new(HashMap::new()),
            })
        }

        fn start_session(&self, spec: StartSessionSpec) -> Result<(), String> {
            if !valid_session_id(&spec.session_id) {
                return Err("Invalid session identifier.".into());
            }
            let mode = validate_remote_mode(&spec.mode)?;
            let dir = expand_remote_dir(&spec.dir)?;
            if !dir.is_dir() {
                return Err(format!("Directory does not exist: {}", dir.display()));
            }
            let session = {
                let mut map = self.sessions.lock().unwrap_or_else(|p| p.into_inner());
                if map.contains_key(&spec.session_id) {
                    return Ok(());
                }
                if map.len() >= MAX_SESSIONS {
                    // Evict ended sessions first.
                    let ended: Vec<String> = map
                        .iter()
                        .filter(|(_, s)| {
                            s.buffer
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .exited()
                                .is_some()
                        })
                        .map(|(k, _)| k.clone())
                        .collect();
                    for k in ended {
                        map.remove(&k);
                    }
                }
                if map.len() >= MAX_SESSIONS {
                    return Err(format!(
                        "Too many active remote Mavi sessions (limit {MAX_SESSIONS})."
                    ));
                }
                let s = SupervisedSession::new();
                map.insert(spec.session_id.clone(), Arc::clone(&s));
                s
            };

            let spawn_res = match spec.backend.as_str() {
                "claude" => spawn_claude_supervised(Arc::clone(&session), &dir, &spec),
                "codex" => spawn_codex_supervised(Arc::clone(&session), &dir, &mode, &spec),
                "acp" => spawn_acp_supervised(Arc::clone(&session), &dir, &spec),
                other => Err(format!("Unsupported backend '{other}'.")),
            };

            if let Err(err) = spawn_res {
                self.sessions
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&spec.session_id);
                return Err(err);
            }
            Ok(())
        }

        fn get_session(&self, session_id: &str) -> Option<Arc<SupervisedSession>> {
            self.sessions
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(session_id)
                .cloned()
        }

        fn stop_session(&self, session_id: &str) -> Result<(), String> {
            let Some(session) = self.get_session(session_id) else {
                return Err("No supervised session with that identifier.".into());
            };
            session.stop();
            Ok(())
        }

        fn stop_all(&self) {
            let all: Vec<Arc<SupervisedSession>> = self
                .sessions
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .values()
                .cloned()
                .collect();
            for s in all {
                s.stop();
            }
        }
    }

    fn expand_remote_dir(raw: &str) -> Result<PathBuf, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.len() > 4096 || trimmed.contains(['\0', '\n', '\r']) {
            return Err("Invalid working directory.".into());
        }
        if trimmed == "~" {
            let home = std::env::var_os("HOME").ok_or("HOME is not set on this host.")?;
            return Ok(PathBuf::from(home));
        }
        if let Some(rest) = trimmed.strip_prefix("~/") {
            let home = std::env::var_os("HOME").ok_or("HOME is not set on this host.")?;
            return Ok(PathBuf::from(home).join(rest));
        }
        let path = PathBuf::from(trimmed);
        if !path.is_absolute() {
            return Err("Working directory must be absolute or ~/.".into());
        }
        Ok(path)
    }

    fn resolve_program(name: &str) -> Result<String, String> {
        let home = std::env::var_os("HOME");
        let path = crate::engine::process::extended_child_path(
            std::env::var_os("PATH").as_deref(),
            home.as_deref(),
        );
        let resolved = crate::engine::process::resolve_spawn_program_with(
            name,
            path.as_deref().or(std::env::var_os("PATH").as_deref()),
            home.as_deref(),
        );
        if !Path::new(&resolved).is_absolute() || !Path::new(&resolved).is_file() {
            return Err(format!("{name} is not installed on this host."));
        }
        Ok(resolved)
    }

    fn spawn_claude_supervised(
        session: Arc<SupervisedSession>,
        dir: &Path,
        spec: &StartSessionSpec,
    ) -> Result<(), String> {
        let program = match spec.binary.as_deref().filter(|s| !s.is_empty()) {
            Some(bin) => resolve_program(bin)?,
            None => resolve_program("claude")?,
        };
        // Defense-in-depth: never pass bypass-switch flag to a remote agent.
        let safe_args: Vec<&String> = spec
            .args
            .iter()
            .filter(|a| a.as_str() != ALLOW_BYPASS_SWITCH)
            .collect();
        let mut cmd = Command::new(&program);
        cmd.args(safe_args)
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for name in crate::agent_env::CLAUDE_CODE_ENV {
            cmd.env_remove(name);
        }
        let (mut child, reg) = crate::procguard::spawn(
            &mut cmd,
            "wayloded mavi claude",
            crate::procguard::Ownership::Owned,
        )
        .map_err(|e| format!("Could not start agent: {e}"))?;

        let mut stdin = child.stdin.take().ok_or("Agent has no stdin pipe.")?;
        let stdout = child.stdout.take().ok_or("Agent has no stdout pipe.")?;
        let stderr = child.stderr.take();
        let reg_arc = Arc::new(reg);
        *session.child.lock().unwrap_or_else(|p| p.into_inner()) = Some(child);
        *session
            .registration
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(Arc::clone(&reg_arc));

        let (in_tx, in_rx) = mpsc::channel::<SessionInput>();
        *session.input_tx.lock().unwrap_or_else(|p| p.into_inner()) = Some(in_tx);

        // Stdin writer thread.
        std::thread::Builder::new()
            .name("mavi-host-stdin".into())
            .spawn(move || {
                for msg in in_rx {
                    match msg {
                        SessionInput::Line(line) => {
                            if stdin.write_all(line.as_bytes()).is_err()
                                || stdin.write_all(b"\n").is_err()
                                || stdin.flush().is_err()
                            {
                                break;
                            }
                        }
                        SessionInput::Stop => break,
                    }
                }
            })
            .map_err(|e| e.to_string())?;

        // Stdout reader thread.
        let out_sess = Arc::clone(&session);
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let out_done = done_tx.clone();
        std::thread::Builder::new()
            .name("mavi-host-stdout".into())
            .spawn(move || {
                read_bounded_lines(stdout, |line| out_sess.emit_line(line));
                let _ = out_done.send(());
            })
            .map_err(|e| e.to_string())?;

        let mut readers = 1usize;
        if let Some(stderr) = stderr {
            let err_sess = Arc::clone(&session);
            let err_done = done_tx.clone();
            std::thread::Builder::new()
                .name("mavi-host-stderr".into())
                .spawn(move || {
                    read_bounded_lines(stderr, |line| err_sess.emit_stderr(line));
                    let _ = err_done.send(());
                })
                .map_err(|e| e.to_string())?;
            readers = 2;
        }
        drop(done_tx);

        // Waiter thread: reaps child and broadcasts exit once readers drain.
        let wait_sess = Arc::clone(&session);
        std::thread::Builder::new()
            .name("mavi-host-wait".into())
            .spawn(move || {
                let status = loop {
                    let polled = {
                        let mut held = wait_sess.child.lock().unwrap_or_else(|p| p.into_inner());
                        match held.as_mut() {
                            Some(child) => match reg_arc.poll(|| child.try_wait()) {
                                Ok(Some(st)) => {
                                    held.take();
                                    Some(Ok(st))
                                }
                                Ok(None) => None,
                                Err(e) => {
                                    held.take();
                                    Some(Err(e))
                                }
                            },
                            None => Some(Err(std::io::Error::other("child missing"))),
                        }
                    };
                    if let Some(res) = polled {
                        break res;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                };
                let deadline = std::time::Instant::now() + Duration::from_millis(1500);
                for _ in 0..readers {
                    let left = deadline.saturating_duration_since(std::time::Instant::now());
                    if done_rx.recv_timeout(left).is_err() {
                        break;
                    }
                }
                match status {
                    Ok(st) => {
                        let desc = match st.code() {
                            Some(0) => "exited".to_owned(),
                            Some(c) => format!("exited with code {c}"),
                            None => "terminated by signal".to_owned(),
                        };
                        wait_sess.mark_exited(desc, st.success());
                    }
                    Err(e) => wait_sess.mark_exited(format!("wait failed: {e}"), false),
                }
            })
            .map_err(|e| e.to_string())?;

        Ok(())
    }

    fn codex_policy_for_remote_mode(
        mode: &str,
    ) -> Result<(CodexApprovalPolicy, CodexSandboxMode), String> {
        match mode {
            "inspect" => Ok((CodexApprovalPolicy::Never, CodexSandboxMode::ReadOnly)),
            "ask" => Ok((
                CodexApprovalPolicy::OnRequest,
                CodexSandboxMode::WorkspaceWrite,
            )),
            "edit" => Ok((
                CodexApprovalPolicy::OnFailure,
                CodexSandboxMode::WorkspaceWrite,
            )),
            _ => Err(
                "Waylode's command gate does not run on this host, so a remote thread runs only as Plan only, Ask first or Edit files."
                    .into(),
            ),
        }
    }

    fn spawn_codex_supervised(
        session: Arc<SupervisedSession>,
        dir: &Path,
        mode: &str,
        spec: &StartSessionSpec,
    ) -> Result<(), String> {
        let (approval_policy, sandbox_mode) = codex_policy_for_remote_mode(mode)?;
        let program = match spec.binary.as_deref().filter(|s| !s.is_empty()) {
            Some(bin) => resolve_program(bin)?,
            None => resolve_program("codex")?,
        };
        let mut cfg = CodexLaunchConfig::default_for_repo(dir.to_string_lossy().as_ref());
        cfg.program = PathBuf::from(program);
        cfg.approval_policy = approval_policy;
        cfg.sandbox_mode = sandbox_mode;

        let (in_tx, in_rx) = mpsc::channel::<SessionInput>();
        *session.input_tx.lock().unwrap_or_else(|p| p.into_inner()) = Some(in_tx);

        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);
        let model = spec.model.clone();
        let resume = spec.resume.clone();

        std::thread::Builder::new()
            .name("mavi-host-codex".into())
            .spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    let _ = ready_tx.send(Err("Failed to build async runtime.".into()));
                    session.mark_exited("failed to build async runtime".into(), false);
                    return;
                };
                rt.block_on(async move {
                    let client = match CodexAppServerClient::spawn(cfg) {
                        Ok(c) => {
                            let _ = ready_tx.send(Ok(()));
                            Arc::new(c)
                        }
                        Err(err) => {
                            let msg = format!("Could not start Codex app-server: {err}");
                            let _ = ready_tx.send(Err(msg.clone()));
                            session.mark_exited(msg, false);
                            return;
                        }
                    };
                    if let Err(err) = client.initialize().await {
                        session.emit_stderr(err.to_string());
                        client.shutdown().await;
                        session.mark_exited(err.to_string(), false);
                        return;
                    }
                    let thread_res = match resume.as_deref() {
                        Some(id) => client.thread_resume(id).await,
                        None => client.thread_start_with_options(model.as_deref()).await,
                    };
                    let thread_id = match thread_res {
                        Ok(id) => id,
                        Err(err) => {
                            session.emit_stderr(err.to_string());
                            client.shutdown().await;
                            session.mark_exited(err.to_string(), false);
                            return;
                        }
                    };
                    session.emit_line(
                        json!({
                            "type": "system",
                            "subtype": "init",
                            "session_id": thread_id,
                            "backend": "codex",
                            "model": model,
                        })
                        .to_string(),
                    );

                    let active_turn: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
                    let nc = Arc::clone(&client);
                    let ns = Arc::clone(&session);
                    let nt = Arc::clone(&active_turn);
                    let notif_task = tokio::spawn(async move {
                        while let Some(notif) = nc.next_notification().await {
                            let (lines, started_tid) = translate_codex_notif(&notif);
                            if let Some(tid) = started_tid {
                                *nt.lock().unwrap_or_else(|p| p.into_inner()) = Some(tid);
                            }
                            if notif.method == "turn/completed" {
                                *nt.lock().unwrap_or_else(|p| p.into_inner()) = None;
                            }
                            for line in lines {
                                ns.emit_line(line);
                            }
                        }
                    });

                    let ac = Arc::clone(&client);
                    let asess = Arc::clone(&session);
                    let appr_task = tokio::spawn(async move {
                        while let Some(req) = ac.next_approval_request().await {
                            asess.emit_line(translate_codex_appr(&req));
                        }
                    });

                    // Bridge blocking `in_rx` onto a tokio unbounded channel.
                    let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel();
                    let _ = std::thread::Builder::new()
                        .name("mavi-host-codex-in".into())
                        .spawn(move || {
                            for msg in in_rx {
                                let stop = matches!(msg, SessionInput::Stop);
                                if cmd_tx.send(msg).is_err() || stop {
                                    break;
                                }
                            }
                        });

                    let mut stopped = false;
                    while let Some(msg) = cmd_rx.recv().await {
                        match msg {
                            SessionInput::Stop => {
                                stopped = true;
                                break;
                            }
                            SessionInput::Line(line) => match parse_client_action(&line) {
                                ClientAction::UserTurn(text) => {
                                    match client.turn_start(&thread_id, &text, None).await {
                                        Ok(tid) => {
                                            *active_turn
                                                .lock()
                                                .unwrap_or_else(|p| p.into_inner()) = Some(tid);
                                        }
                                        Err(err) => {
                                            session.emit_stderr(err.to_string());
                                            session.emit_line(
                                                json!({
                                                    "type": "result",
                                                    "subtype": "failed",
                                                    "is_error": true,
                                                    "backend": "codex"
                                                })
                                                .to_string(),
                                            );
                                        }
                                    }
                                }
                                ClientAction::PermissionAnswer { request_id, allow } => {
                                    let dec = if allow {
                                        ApprovalDecisionKind::AllowOnce
                                    } else {
                                        ApprovalDecisionKind::Deny
                                    };
                                    if let Err(err) =
                                        client.resolve_approval(&request_id, dec).await
                                    {
                                        session.emit_stderr(err.to_string());
                                    }
                                }
                                ClientAction::Interrupt => {
                                    let tid = active_turn
                                        .lock()
                                        .unwrap_or_else(|p| p.into_inner())
                                        .clone()
                                        .unwrap_or_default();
                                    if !tid.is_empty() {
                                        if let Err(err) =
                                            client.turn_interrupt(&thread_id, &tid).await
                                        {
                                            session.emit_stderr(err.to_string());
                                        }
                                    }
                                }
                                ClientAction::Ignore => {}
                            },
                        }
                    }

                    notif_task.abort();
                    appr_task.abort();
                    client.shutdown().await;
                    session.mark_exited(
                        if stopped { "stopped" } else { "ended" }.to_owned(),
                        stopped,
                    );
                });
            })
            .map_err(|e| e.to_string())?;

        ready_rx
            .recv()
            .map_err(|_| "Codex supervisor exited before startup.".to_string())?
    }

    fn spawn_acp_supervised(
        session: Arc<SupervisedSession>,
        dir: &Path,
        spec: &StartSessionSpec,
    ) -> Result<(), String> {
        let binary = spec
            .binary
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("ACP session requires a launcher binary.")?
            .to_owned();
        let cwd = dir.to_string_lossy().into_owned();
        let mut cfg = AcpLaunchConfig::new(binary, &cwd);
        cfg.args = spec.args.clone();
        // Never inherit or forward local secrets; rely on the remote host environment.

        let (in_tx, in_rx) = mpsc::channel::<SessionInput>();
        *session.input_tx.lock().unwrap_or_else(|p| p.into_inner()) = Some(in_tx);

        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);
        let model = spec.model.clone();

        std::thread::Builder::new()
            .name("mavi-host-acp".into())
            .spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    let _ = ready_tx.send(Err("Failed to build async runtime.".into()));
                    session.mark_exited("failed to build async runtime".into(), false);
                    return;
                };
                rt.block_on(async move {
                    let client = match AcpClient::spawn(cfg, None) {
                        Ok(c) => {
                            let _ = ready_tx.send(Ok(()));
                            Arc::new(c)
                        }
                        Err(err) => {
                            let msg = err.to_string();
                            let _ = ready_tx.send(Err(msg.clone()));
                            session.emit_stderr(msg.clone());
                            session.mark_exited(msg, false);
                            return;
                        }
                    };
                    if let Err(err) = client.initialize().await {
                        session.emit_stderr(err.to_string());
                        client.shutdown().await;
                        session.mark_exited(err.to_string(), false);
                        return;
                    }
                    let sess = match client.new_session(cwd, Vec::new()).await {
                        Ok(s) => s,
                        Err(err) => {
                            session.emit_stderr(err.to_string());
                            client.shutdown().await;
                            session.mark_exited(err.to_string(), false);
                            return;
                        }
                    };
                    let acp_sid = sess.session_id;
                    session.emit_line(
                        json!({
                            "type": "system",
                            "subtype": "init",
                            "session_id": acp_sid,
                            "backend": "acp",
                            "model": model,
                        })
                        .to_string(),
                    );

                    let ec = Arc::clone(&client);
                    let es = Arc::clone(&session);
                    let ev_task = tokio::spawn(async move {
                        while let Some(ev) = ec.next_event().await {
                            let is_closed = matches!(ev, AcpEvent::Closed);
                            for line in translate_acp_ev(&ev) {
                                es.emit_line(line);
                            }
                            if is_closed {
                                break;
                            }
                        }
                    });

                    let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel();
                    let _ = std::thread::Builder::new()
                        .name("mavi-host-acp-in".into())
                        .spawn(move || {
                            for msg in in_rx {
                                let stop = matches!(msg, SessionInput::Stop);
                                if cmd_tx.send(msg).is_err() || stop {
                                    break;
                                }
                            }
                        });

                    let mut stopped = false;
                    while let Some(msg) = cmd_rx.recv().await {
                        match msg {
                            SessionInput::Stop => {
                                stopped = true;
                                break;
                            }
                            SessionInput::Line(line) => match parse_client_action(&line) {
                                ClientAction::UserTurn(text) => {
                                    let c = Arc::clone(&client);
                                    let sid = acp_sid.clone();
                                    let s = Arc::clone(&session);
                                    tokio::spawn(async move {
                                        let out = match c
                                            .prompt(sid, vec![ContentBlock::text(text)])
                                            .await
                                        {
                                            Ok(res) => {
                                                let is_error =
                                                    !matches!(res.stop_reason, StopReason::EndTurn);
                                                let subtype = match res.stop_reason {
                                                    StopReason::EndTurn => "success",
                                                    StopReason::Cancelled => "interrupted",
                                                    _ => "failed",
                                                };
                                                let mut obj = json!({
                                                    "type": "result",
                                                    "subtype": subtype,
                                                    "is_error": is_error,
                                                    "backend": "acp",
                                                });
                                                if let Some(cost) = res.total_cost_usd {
                                                    obj["total_cost_usd"] = json!(cost);
                                                }
                                                obj.to_string()
                                            }
                                            Err(err) => {
                                                s.emit_stderr(err.to_string());
                                                json!({
                                                    "type": "result",
                                                    "subtype": "failed",
                                                    "is_error": true,
                                                    "backend": "acp",
                                                })
                                                .to_string()
                                            }
                                        };
                                        s.emit_line(out);
                                    });
                                }
                                ClientAction::PermissionAnswer { request_id, allow } => {
                                    let dec = if allow {
                                        let allow_opt = client
                                            .open_permissions()
                                            .into_iter()
                                            .find(|p| p.request_id == request_id)
                                            .and_then(|p| {
                                                p.params
                                                    .options
                                                    .into_iter()
                                                    .find(|o| {
                                                        matches!(
                                                            o.kind,
                                                            PermissionOptionKind::AllowOnce
                                                        )
                                                    })
                                                    .map(|o| o.option_id)
                                            });
                                        match allow_opt {
                                            Some(option_id) => {
                                                AcpPermissionDecision::SelectOption { option_id }
                                            }
                                            None => AcpPermissionDecision::Cancel,
                                        }
                                    } else {
                                        AcpPermissionDecision::Cancel
                                    };
                                    if let Err(err) =
                                        client.resolve_permission(&request_id, dec).await
                                    {
                                        session.emit_stderr(err.to_string());
                                    }
                                }
                                ClientAction::Interrupt => {
                                    if let Err(err) = client.cancel(&acp_sid).await {
                                        session.emit_stderr(err.to_string());
                                    }
                                }
                                ClientAction::Ignore => {}
                            },
                        }
                    }

                    ev_task.abort();
                    client.shutdown().await;
                    session.mark_exited(
                        if stopped { "stopped" } else { "ended" }.to_owned(),
                        stopped,
                    );
                });
            })
            .map_err(|e| e.to_string())?;

        ready_rx
            .recv()
            .map_err(|_| "ACP supervisor exited before startup.".to_string())?
    }

    enum ClientAction {
        UserTurn(String),
        PermissionAnswer { request_id: String, allow: bool },
        Interrupt,
        Ignore,
    }

    fn parse_client_action(line: &str) -> ClientAction {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return ClientAction::Ignore;
        };
        match value.get("type").and_then(Value::as_str) {
            Some("user") => {
                if let Some(content) = value.pointer("/message/content") {
                    if let Some(text) = content.as_str() {
                        return ClientAction::UserTurn(text.to_owned());
                    }
                    if let Some(arr) = content.as_array() {
                        let text: String = arr
                            .iter()
                            .filter_map(|b| b.get("text").and_then(Value::as_str))
                            .collect::<Vec<_>>()
                            .join("\n");
                        if !text.is_empty() {
                            return ClientAction::UserTurn(text);
                        }
                    }
                }
                ClientAction::Ignore
            }
            Some("control_response") => {
                let req_id = value
                    .pointer("/response/request_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let behavior = value
                    .pointer("/response/response/behavior")
                    .and_then(Value::as_str)
                    .unwrap_or("deny");
                if !req_id.is_empty() {
                    ClientAction::PermissionAnswer {
                        request_id: req_id.to_owned(),
                        allow: behavior == "allow",
                    }
                } else {
                    ClientAction::Ignore
                }
            }
            Some("control_request")
                if value.pointer("/request/subtype").and_then(Value::as_str)
                    == Some("interrupt") =>
            {
                ClientAction::Interrupt
            }
            _ => ClientAction::Ignore,
        }
    }

    fn translate_codex_notif(notif: &CodexNotification) -> (Vec<String>, Option<String>) {
        let mut lines = Vec::new();
        let mut started_tid = None;
        let params = &notif.params;
        match notif.method.as_str() {
            "turn/started" => {
                let turn_id = params
                    .get("turnId")
                    .or_else(|| params.get("turn_id"))
                    .or_else(|| params.pointer("/turn/id"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                started_tid = turn_id.clone();
                lines.push(
                    json!({ "type": "mavi_codex_turn_started", "turn_id": turn_id }).to_string(),
                );
            }
            "item/agentMessage/delta"
            | "agentMessage/delta"
            | "codex/event/agent_message_delta" => {
                if let Some(delta) = params
                    .get("delta")
                    .or_else(|| params.get("text"))
                    .and_then(Value::as_str)
                {
                    lines.push(
                        json!({
                            "type": "stream_event",
                            "event": {
                                "type": "content_block_delta",
                                "delta": { "type": "text_delta", "text": delta }
                            }
                        })
                        .to_string(),
                    );
                }
            }
            "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
                if let Some(delta) = params
                    .get("delta")
                    .or_else(|| params.get("text"))
                    .and_then(Value::as_str)
                {
                    lines.push(
                        json!({
                            "type": "stream_event",
                            "event": {
                                "type": "content_block_delta",
                                "delta": { "type": "thinking_delta", "thinking": delta }
                            }
                        })
                        .to_string(),
                    );
                }
            }
            "item/completed" => {
                let item = params.get("item").unwrap_or(params);
                let item_type = item.get("type").and_then(Value::as_str).unwrap_or_default();
                if matches!(item_type, "agentMessage" | "agent_message") {
                    if let Some(text) = item
                        .get("text")
                        .or_else(|| item.get("content"))
                        .and_then(Value::as_str)
                    {
                        lines.push(
                            json!({
                                "type": "assistant",
                                "message": {
                                    "role": "assistant",
                                    "content": [{ "type": "text", "text": text }]
                                }
                            })
                            .to_string(),
                        );
                    }
                }
            }
            "turn/completed" => {
                let status = params
                    .get("status")
                    .or_else(|| params.pointer("/turn/status"))
                    .and_then(Value::as_str)
                    .unwrap_or("completed");
                let is_error = matches!(status, "failed" | "interrupted" | "cancelled");
                let subtype = if is_error { status } else { "success" };
                lines.push(
                    json!({
                        "type": "result",
                        "subtype": subtype,
                        "is_error": is_error,
                        "backend": "codex",
                    })
                    .to_string(),
                );
            }
            _ => {}
        }
        (lines, started_tid)
    }

    fn translate_codex_appr(req: &CodexApprovalRequest) -> String {
        let tool_name = match req.method.as_str() {
            "item/fileChange/requestApproval" | "applyPatchApproval" => "Edit",
            _ => "Bash",
        };
        let parsed = serde_json::from_str::<Value>(&req.canonical_bytes).unwrap_or(Value::Null);
        let mut input = json!({
            "summary": req.summary,
            "method": req.method,
            "thread_id": req.thread_id,
            "turn_id": req.turn_id,
            "input_sha256": req.input_sha256,
        });
        for key in ["command", "reason", "changes"] {
            if let Some(v) = parsed.get(key) {
                input[key] = v.clone();
            }
        }
        json!({
            "type": "control_request",
            "request_id": req.item_id,
            "request": {
                "subtype": "can_use_tool",
                "tool_name": tool_name,
                "input": input,
                "tool_use_id": req.item_id,
            }
        })
        .to_string()
    }

    fn translate_acp_ev(event: &AcpEvent) -> Vec<String> {
        let mut lines = Vec::new();
        match event {
            AcpEvent::SessionUpdate(SessionUpdateNotification { update, .. }) => match update {
                SessionUpdate::AgentMessageChunk { content } => {
                    if let Some(text) = content.as_text() {
                        lines.push(
                            json!({
                                "type": "stream_event",
                                "event": {
                                    "type": "content_block_delta",
                                    "delta": { "type": "text_delta", "text": text }
                                }
                            })
                            .to_string(),
                        );
                    }
                }
                SessionUpdate::AgentThoughtChunk { content } => {
                    if let Some(text) = content.as_text() {
                        lines.push(
                            json!({
                                "type": "stream_event",
                                "event": {
                                    "type": "content_block_delta",
                                    "delta": { "type": "thinking_delta", "thinking": text }
                                }
                            })
                            .to_string(),
                        );
                    }
                }
                SessionUpdate::ToolCall {
                    tool_call_id,
                    title,
                    kind,
                    raw_input,
                    ..
                } => {
                    let tool_name = match kind.as_deref() {
                        Some("edit") | Some("delete") | Some("move") => "Edit",
                        Some("execute") => "Bash",
                        Some("read") => "Read",
                        _ => title.as_str(),
                    };
                    lines.push(
                        json!({
                            "type": "assistant",
                            "message": {
                                "role": "assistant",
                                "content": [{
                                    "type": "tool_use",
                                    "id": tool_call_id,
                                    "name": tool_name,
                                    "input": raw_input.clone().unwrap_or_else(|| json!({ "title": title }))
                                }]
                            }
                        })
                        .to_string(),
                    );
                }
                SessionUpdate::ToolCallUpdate {
                    tool_call_id,
                    status,
                    raw_output,
                    ..
                } => {
                    let is_error = status.as_deref() == Some("failed");
                    let text = raw_output
                        .as_ref()
                        .map(|v| v.to_string())
                        .unwrap_or_default();
                    lines.push(
                        json!({
                            "type": "user",
                            "message": {
                                "role": "user",
                                "content": [{
                                    "type": "tool_result",
                                    "tool_use_id": tool_call_id,
                                    "is_error": is_error,
                                    "content": text
                                }]
                            }
                        })
                        .to_string(),
                    );
                }
                SessionUpdate::Plan { entries } => {
                    lines.push(json!({ "type": "mavi_acp_plan", "entries": entries }).to_string());
                }
                _ => {}
            },
            AcpEvent::PermissionRequest(req) => {
                let tool_name = match req.params.tool_call.kind.as_deref() {
                    Some("edit") | Some("delete") | Some("move") => "Edit",
                    Some("execute") => "Bash",
                    _ => req.params.tool_call.title.as_deref().unwrap_or("Tool"),
                };
                lines.push(
                    json!({
                        "type": "control_request",
                        "request_id": req.request_id,
                        "request": {
                            "subtype": "can_use_tool",
                            "tool_name": tool_name,
                            "input": {
                                "title": req.params.tool_call.title,
                                "raw_input": req.params.tool_call.raw_input,
                                "options": req.params.options,
                            },
                            "tool_use_id": req.request_id,
                        }
                    })
                    .to_string(),
                );
            }
            AcpEvent::StderrLine(line) => {
                let text = dc_redact::redact_secrets(line);
                lines.push(json!({ "type": "mavi_stderr", "text": text }).to_string());
            }
            AcpEvent::DiagnosticLine(line) => lines.push(line.clone()),
            AcpEvent::Closed => {}
        }
        lines
    }

    fn read_bounded_lines<R: Read>(reader: R, mut on_line: impl FnMut(String)) {
        let mut reader = BufReader::new(reader);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            let mut total = 0usize;
            let mut over = false;
            loop {
                match reader.fill_buf() {
                    Ok([]) => {
                        if !over && !buf.is_empty() {
                            on_line(String::from_utf8_lossy(&buf).into_owned());
                        }
                        return;
                    }
                    Ok(chunk) => {
                        let nl = chunk.iter().position(|&b| b == b'\n');
                        let take = nl.map_or(chunk.len(), |i| i + 1);
                        let end = nl.unwrap_or(chunk.len());
                        total += end;
                        if total <= MAX_READ_LINE && !over {
                            buf.extend_from_slice(&chunk[..end]);
                        } else {
                            over = true;
                            buf.clear();
                        }
                        reader.consume(take);
                        if nl.is_some() {
                            break;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => return,
                }
            }
            if !over {
                if buf.last() == Some(&b'\r') {
                    buf.pop();
                }
                if !buf.is_empty() {
                    on_line(String::from_utf8_lossy(&buf).into_owned());
                }
            }
        }
    }

    fn handle_connection(server: Arc<HostServer>, stream: UnixStream) {
        let expected_uid = current_euid();
        if crate::local_socket::peer_uid(&stream) != Some(expected_uid) {
            return;
        }
        let Ok(mut writer) = stream.try_clone() else {
            return;
        };
        let mut reader = BufReader::new(stream);
        let mut first_line = String::new();
        if reader.read_line(&mut first_line).unwrap_or(0) == 0 {
            return;
        }
        let req: HostRpc = match serde_json::from_str(first_line.trim()) {
            Ok(req) => req,
            Err(err) => {
                let _ = write_json_line(
                    &mut writer,
                    &RpcReply {
                        ok: false,
                        error: Some(format!("Invalid request: {err}")),
                        pending: Vec::new(),
                    },
                );
                return;
            }
        };

        match req {
            HostRpc::Ping => {
                let _ = write_json_line(
                    &mut writer,
                    &RpcReply {
                        ok: true,
                        error: None,
                        pending: Vec::new(),
                    },
                );
            }
            HostRpc::Start { spec } => {
                let reply = match server.start_session(spec) {
                    Ok(()) => RpcReply {
                        ok: true,
                        error: None,
                        pending: Vec::new(),
                    },
                    Err(err) => RpcReply {
                        ok: false,
                        error: Some(err),
                        pending: Vec::new(),
                    },
                };
                let _ = write_json_line(&mut writer, &reply);
            }
            HostRpc::Stop { session_id } => {
                let reply = match server.stop_session(&session_id) {
                    Ok(()) => RpcReply {
                        ok: true,
                        error: None,
                        pending: Vec::new(),
                    },
                    Err(err) => RpcReply {
                        ok: false,
                        error: Some(err),
                        pending: Vec::new(),
                    },
                };
                let _ = write_json_line(&mut writer, &reply);
            }
            HostRpc::Attach {
                session_id,
                after_seq,
            } => {
                let Some(session) = server.get_session(&session_id) else {
                    let _ = write_json_line(
                        &mut writer,
                        &RpcReply {
                            ok: false,
                            error: Some("No supervised session found.".into()),
                            pending: Vec::new(),
                        },
                    );
                    return;
                };
                let AttachState {
                    backlog,
                    pending,
                    exited,
                    rx: rx_opt,
                } = session.attach(after_seq);
                if write_json_line(
                    &mut writer,
                    &RpcReply {
                        ok: true,
                        error: None,
                        pending,
                    },
                )
                .is_err()
                {
                    return;
                }
                let mut last_seq = after_seq;
                for entry in backlog {
                    if entry.seq > last_seq {
                        last_seq = entry.seq;
                        if writeln!(writer, "{}", format_wire_event(entry.seq, &entry.line))
                            .is_err()
                        {
                            return;
                        }
                    }
                }
                let _ = writer.flush();

                if let Some((exit, ok)) = exited {
                    let _ = writeln!(writer, "{}", format_wire_exit(&exit, ok));
                    let _ = writer.flush();
                    return;
                }

                let Some(rx) = rx_opt else {
                    return;
                };

                // Reader thread forwards attached client stdin to the supervised session.
                let client_closed = Arc::new(AtomicBool::new(false));
                let closed_flag = Arc::clone(&client_closed);
                let in_session = Arc::clone(&session);
                let _ = std::thread::Builder::new()
                    .name("mavi-host-conn-in".into())
                    .spawn(move || {
                        let mut line = String::new();
                        loop {
                            line.clear();
                            match reader.read_line(&mut line) {
                                Ok(0) | Err(_) => break,
                                Ok(_) => {
                                    let trimmed = line.trim_end_matches(['\r', '\n']);
                                    if !trimmed.is_empty() {
                                        let _ = in_session.send_input(trimmed.to_owned());
                                    }
                                }
                            }
                        }
                        closed_flag.store(true, Ordering::Release);
                    });

                loop {
                    if client_closed.load(Ordering::Acquire) {
                        break;
                    }
                    match rx.recv_timeout(Duration::from_millis(100)) {
                        Ok(BroadcastEvent::Line(entry)) => {
                            if entry.seq > last_seq {
                                last_seq = entry.seq;
                                if writeln!(writer, "{}", format_wire_event(entry.seq, &entry.line))
                                    .is_err()
                                    || writer.flush().is_err()
                                {
                                    break;
                                }
                            }
                        }
                        Ok(BroadcastEvent::Exit { exit, ok }) => {
                            let _ = writeln!(writer, "{}", format_wire_exit(&exit, ok));
                            let _ = writer.flush();
                            break;
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
            }
        }
    }

    fn write_json_line<W: Write, T: Serialize>(w: &mut W, value: &T) -> std::io::Result<()> {
        let text = serde_json::to_string(value).map_err(std::io::Error::other)?;
        w.write_all(text.as_bytes())?;
        w.write_all(b"\n")?;
        w.flush()
    }

    /// Runs the `wayloded --mavi-host` Unix socket server until `shutdown` is set.
    pub fn serve_host(socket_dir: &Path, shutdown: Arc<AtomicBool>) -> Result<(), String> {
        let sock_path = socket_dir.join(SOCKET_NAME);
        let listener: UnixListener =
            crate::local_socket::bind_private(&sock_path, "mavi host socket")?;
        let server = HostServer::new();

        use std::os::unix::io::AsRawFd;
        while !shutdown.load(Ordering::Acquire) {
            if !crate::local_socket::wait_readable(listener.as_raw_fd(), Duration::from_millis(200))
            {
                continue;
            }
            match listener.accept() {
                Ok((stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let srv = Arc::clone(&server);
                    let _ = std::thread::Builder::new()
                        .name("mavi-host-conn".into())
                        .spawn(move || handle_connection(srv, stream));
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                Err(_) => continue,
            }
        }

        server.stop_all();
        let _ = std::fs::remove_file(&sock_path);
        Ok(())
    }

    /// Connects to `mavi-host.sock` in `socket_dir`, auto-starting a detached
    /// `wayloded --mavi-host` daemon if none is listening yet.
    pub fn ensure_host_running(socket_dir: &Path) -> Result<UnixStream, String> {
        let sock_path = socket_dir.join(SOCKET_NAME);
        if let Ok(stream) = UnixStream::connect(&sock_path) {
            return Ok(stream);
        }
        let exe = std::env::current_exe()
            .map_err(|e| format!("Could not resolve current wayloded executable: {e}"))?;
        let args = vec![
            std::ffi::OsString::from("--mavi-host"),
            std::ffi::OsString::from("--socket-dir"),
            socket_dir.as_os_str().to_os_string(),
        ];
        crate::procguard::spawn_detached(&exe, &args)
            .map_err(|e| format!("Could not start wayloded --mavi-host: {e}"))?;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if let Ok(stream) = UnixStream::connect(&sock_path) {
                return Ok(stream);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Err("Timed out waiting for wayloded --mavi-host socket.".into())
    }

    /// Sends a `Start` RPC to `wayloded --mavi-host`, auto-starting it if needed.
    pub fn client_start(socket_dir: &Path, spec: StartSessionSpec) -> Result<(), String> {
        let mut stream = ensure_host_running(socket_dir)?;
        write_json_line(&mut stream, &HostRpc::Start { spec })
            .map_err(|e| format!("Failed to send start request: {e}"))?;
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .map_err(|e| format!("Failed to read start reply: {e}"))?;
        let reply: RpcReply =
            serde_json::from_str(line.trim()).map_err(|e| format!("Invalid start reply: {e}"))?;
        if reply.ok {
            Ok(())
        } else {
            Err(reply
                .error
                .unwrap_or_else(|| "wayloded --mavi-host refused to start session.".into()))
        }
    }

    /// Sends a `Stop` RPC to `wayloded --mavi-host`.
    pub fn client_stop(socket_dir: &Path, session_id: &str) -> Result<(), String> {
        let sock_path = socket_dir.join(SOCKET_NAME);
        let mut stream = UnixStream::connect(&sock_path)
            .map_err(|e| format!("Could not connect to wayloded --mavi-host: {e}"))?;
        write_json_line(
            &mut stream,
            &HostRpc::Stop {
                session_id: session_id.to_owned(),
            },
        )
        .map_err(|e| format!("Failed to send stop request: {e}"))?;
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .map_err(|e| format!("Failed to read stop reply: {e}"))?;
        let reply: RpcReply =
            serde_json::from_str(line.trim()).map_err(|e| format!("Invalid stop reply: {e}"))?;
        if reply.ok {
            Ok(())
        } else {
            Err(reply
                .error
                .unwrap_or_else(|| "Could not stop supervised session.".into()))
        }
    }

    /// Attaches stdio to a supervised session on `wayloded --mavi-host`,
    /// replaying all events with `seq > after_seq` and bridging stdin/stdout.
    pub fn client_attach(
        socket_dir: &Path,
        session_id: &str,
        after_seq: u64,
    ) -> Result<(), String> {
        let sock_path = socket_dir.join(SOCKET_NAME);
        let mut stream = UnixStream::connect(&sock_path)
            .map_err(|e| format!("Could not connect to wayloded --mavi-host: {e}"))?;
        write_json_line(
            &mut stream,
            &HostRpc::Attach {
                session_id: session_id.to_owned(),
                after_seq,
            },
        )
        .map_err(|e| format!("Failed to send attach request: {e}"))?;

        let mut writer_sock = stream
            .try_clone()
            .map_err(|e| format!("Failed to clone socket: {e}"))?;
        let mut reader_sock = BufReader::new(stream);
        let mut first = String::new();
        reader_sock
            .read_line(&mut first)
            .map_err(|e| format!("Failed to read attach reply: {e}"))?;
        let reply: RpcReply =
            serde_json::from_str(first.trim()).map_err(|e| format!("Invalid attach reply: {e}"))?;
        if !reply.ok {
            return Err(reply
                .error
                .unwrap_or_else(|| "Attach to supervised session failed.".into()));
        }

        // Forward process stdin -> Unix socket.
        let _ = std::thread::Builder::new()
            .name("mavi-attach-stdin".into())
            .spawn(move || {
                let stdin = std::io::stdin();
                let mut lock = stdin.lock();
                let mut line = String::new();
                loop {
                    line.clear();
                    match lock.read_line(&mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            if writer_sock.write_all(line.as_bytes()).is_err()
                                || writer_sock.flush().is_err()
                            {
                                break;
                            }
                        }
                    }
                }
                let _ = writer_sock.shutdown(std::net::Shutdown::Write);
            });

        // Forward Unix socket -> process stdout.
        let stdout = std::io::stdout();
        let mut out = stdout.lock();
        let mut line = String::new();
        loop {
            line.clear();
            match reader_sock.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    if out.write_all(line.as_bytes()).is_err() || out.flush().is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        Ok(())
    }
}

#[cfg(unix)]
pub use unix_impl::{client_attach, client_start, client_stop, ensure_host_running, serve_host};

#[cfg(not(unix))]
pub fn serve_host(
    _socket_dir: &Path,
    _shutdown: Arc<std::sync::atomic::AtomicBool>,
) -> Result<(), String> {
    Err("wayloded --mavi-host is only supported on Unix hosts.".into())
}

#[cfg(not(unix))]
pub fn client_start(_socket_dir: &Path, _spec: StartSessionSpec) -> Result<(), String> {
    Err("wayloded --mavi-start is only supported on Unix hosts.".into())
}

#[cfg(not(unix))]
pub fn client_stop(_socket_dir: &Path, _session_id: &str) -> Result<(), String> {
    Err("wayloded --mavi-stop is only supported on Unix hosts.".into())
}

#[cfg(not(unix))]
pub fn client_attach(_socket_dir: &Path, _session_id: &str, _after_seq: u64) -> Result<(), String> {
    Err("wayloded --mavi-attach is only supported on Unix hosts.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_buffer_assigns_monotonic_seq_and_tracks_pending_permissions() {
        let mut buf = ReplayBuffer::new();
        let e1 = buf.push_line(r#"{"type":"system","subtype":"init","session_id":"abc"}"#.into());
        assert_eq!(e1.seq, 1);

        let perm = r#"{"type":"control_request","request_id":"req-1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls"}}}"#;
        let e2 = buf.push_line(perm.into());
        assert_eq!(e2.seq, 2);
        assert_eq!(buf.pending_ids(), vec!["req-1"]);

        // Reconnect from seq 1 replays only seq 2.
        let missed = buf.entries_after(1);
        assert_eq!(missed.len(), 1);
        assert_eq!(missed[0].seq, 2);
        assert_eq!(missed[0].line, perm);

        // Answering the permission clears it from pending.
        buf.track_incoming(
            r#"{"type":"control_response","response":{"subtype":"success","request_id":"req-1","response":{"behavior":"allow"}}}"#,
        );
        assert!(buf.pending_ids().is_empty());

        let e3 = buf.push_line(r#"{"type":"result","subtype":"success"}"#.into());
        assert_eq!(e3.seq, 3);
        assert_eq!(buf.entries_after(2).len(), 1);
        assert_eq!(buf.entries_after(3).len(), 0);
    }

    #[test]
    fn remote_mode_validation_enforces_ssh_modes() {
        for ok in ["inspect", "ask", "edit", " ask "] {
            assert!(validate_remote_mode(ok).is_ok(), "{ok}");
        }
        for bad in ["bypass", "auto_review", "preapproved", "yolo", ""] {
            assert!(validate_remote_mode(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn host_wire_envelopes_round_trip() {
        let line = format_wire_event(42, r#"{"type":"assistant"}"#);
        assert_eq!(
            decode_host_line(line),
            DecodedHostLine::Event {
                seq: 42,
                line: r#"{"type":"assistant"}"#.into()
            }
        );
        let exit = format_wire_exit("exited", true);
        assert_eq!(
            decode_host_line(exit),
            DecodedHostLine::Exit {
                exit: "exited".into(),
                ok: true
            }
        );
        assert_eq!(
            decode_host_line(r#"{"type":"assistant"}"#.into()),
            DecodedHostLine::Raw(r#"{"type":"assistant"}"#.into())
        );
    }

    #[cfg(unix)]
    #[test]
    fn host_server_binds_0600_in_0700_dir_and_replays_across_disconnect() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixStream;
        use std::sync::atomic::{AtomicBool, Ordering};

        let base = tempfile::tempdir().unwrap();
        let sock_dir = base.path().join("host");
        let work_dir = base.path().join("work");
        std::fs::create_dir(&work_dir).unwrap();

        let shutdown = Arc::new(AtomicBool::new(false));
        let srv_dir = sock_dir.clone();
        let srv_stop = Arc::clone(&shutdown);
        let handle = std::thread::spawn(move || {
            serve_host(&srv_dir, srv_stop).unwrap();
        });

        let sock_path = sock_dir.join(SOCKET_NAME);
        assert!(
            crate::test_support::wait_until(Duration::from_secs(5), || sock_path.exists()),
            "host socket should be created"
        );

        // Verify 0700 directory and 0600 socket permissions.
        let dir_mode = std::fs::metadata(&sock_dir).unwrap().permissions().mode() & 0o777;
        let sock_mode = std::fs::metadata(&sock_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700, "socket directory must be 0700");
        assert_eq!(sock_mode, 0o600, "socket file must be 0600");

        // Fake agent script: emits line 1 + a pending permission request,
        // waits for an answer on stdin, then emits a result line.
        let script = r#"
printf '{"type":"system","subtype":"init","session_id":"0d235a3d-03cf-44a9-ad04-effb59321456"}\n'
printf '{"type":"control_request","request_id":"perm-42","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"echo hi"}}}\n'
read answer
printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"got:%s"}]}}\n' "$answer"
printf '{"type":"result","subtype":"success","total_cost_usd":0.01}\n'
"#;
        let spec = StartSessionSpec {
            session_id: "sess-1".into(),
            backend: "claude".into(),
            dir: work_dir.to_string_lossy().into_owned(),
            mode: "ask".into(),
            model: None,
            resume: None,
            binary: Some("/bin/sh".into()),
            args: vec!["-c".into(), script.into()],
        };
        client_start(&sock_dir, spec).unwrap();

        // First attach: read seq 1 (init) and seq 2 (permission request), then drop connection!
        let mut s1 = UnixStream::connect(&sock_path).unwrap();
        writeln!(
            s1,
            "{}",
            serde_json::to_string(&HostRpc::Attach {
                session_id: "sess-1".into(),
                after_seq: 0,
            })
            .unwrap()
        )
        .unwrap();
        s1.flush().unwrap();
        let mut r1 = BufReader::new(s1);
        let mut line = String::new();
        r1.read_line(&mut line).unwrap();
        let ack: RpcReply = serde_json::from_str(line.trim()).unwrap();
        assert!(ack.ok);

        line.clear();
        r1.read_line(&mut line).unwrap();
        let ev1 = decode_host_line(line.trim().to_owned());
        assert!(matches!(ev1, DecodedHostLine::Event { seq: 1, .. }));

        // Disconnect BEFORE reading seq 2!
        drop(r1);

        // Second attach with after_seq=1: must replay seq 2 (pending permission),
        // then allow answering it and receiving seq 3 + seq 4 + exit!
        let mut s2 = UnixStream::connect(&sock_path).unwrap();
        writeln!(
            s2,
            "{}",
            serde_json::to_string(&HostRpc::Attach {
                session_id: "sess-1".into(),
                after_seq: 1,
            })
            .unwrap()
        )
        .unwrap();
        s2.flush().unwrap();
        let mut w2 = s2.try_clone().unwrap();
        let mut r2 = BufReader::new(s2);
        line.clear();
        r2.read_line(&mut line).unwrap();
        let ack2: RpcReply = serde_json::from_str(line.trim()).unwrap();
        assert!(ack2.ok);
        assert_eq!(ack2.pending, vec!["perm-42"]);

        line.clear();
        r2.read_line(&mut line).unwrap();
        match decode_host_line(line.trim().to_owned()) {
            DecodedHostLine::Event { seq, line: inner } => {
                assert_eq!(seq, 2);
                assert!(inner.contains("perm-42"));
            }
            other => panic!("expected seq 2 replay, got {other:?}"),
        }

        // Answer the pending permission after reattach!
        writeln!(
            w2,
            r#"{{"type":"control_response","response":{{"subtype":"success","request_id":"perm-42","response":{{"behavior":"allow"}}}}}}"#
        )
        .unwrap();
        w2.flush().unwrap();

        let mut got_result = false;
        let mut got_exit = false;
        for _ in 0..10 {
            line.clear();
            if r2.read_line(&mut line).unwrap() == 0 {
                break;
            }
            match decode_host_line(line.trim().to_owned()) {
                DecodedHostLine::Event { line: inner, .. } => {
                    if inner.contains(r#""type":"result""#) {
                        got_result = true;
                    }
                }
                DecodedHostLine::Exit { ok, .. } => {
                    assert!(ok);
                    got_exit = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(
            got_result,
            "expected result event after answering permission"
        );
        assert!(got_exit, "expected clean host exit event");

        shutdown.store(true, Ordering::Release);
        handle.join().unwrap();
    }
}
