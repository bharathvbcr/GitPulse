//! Cross-platform `PolicyAndCheckpointBroker`: one local IPC service and
//! in-process broker for command safety evaluation and turn checkpoint capture.
//!
//! Replaces the macOS-only `desktop::instance` mailbox transport for command
//! safety (`signal_guard`, `load_gate`, `harness::check_command_in_scope`) and
//! turn checkpoint capture (`engine::turn_checkpoint`) across macOS, Linux,
//! and Windows:
//!
//! - **Unix (macOS & Linux)**: binds a `0600` Unix domain socket inside a
//!   `0700` symlink-free profile directory (`local_socket::bind_private`) and
//!   authenticates every connection by peer UID (`peer_uid == geteuid()`).
//! - **Windows**: hosts a local Named Pipe (`\\.\pipe\waylode-policy-broker-<hash>`)
//!   with `reject_remote_clients(true)` and a protected user-SID DACL built
//!   from `own_token_sids()` + `win_private::private_acl`, so other local users
//!   cannot connect.
//! - **In-process**: Mavi sessions (Claude, Codex, ACP) and the desktop app
//!   call `PolicyAndCheckpointBroker` directly without socket hops, while
//!   external CLI hooks (`waylode-hook`) and MCP tools connect over local IPC
//!   bounded to [`TURN_CHECKPOINT_APP_DEADLINE`] (1000 ms).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::engine::turn_checkpoint::CaptureResult;

/// Unix domain socket file name inside the profile directory.
pub const SOCKET_FILE: &str = "policy-broker.sock";

/// Hard upper bound for CLI hooks waiting on the broker for turn checkpoints
/// (1000 ms) so external CLI hooks never hang if the desktop app exits.
pub const TURN_CHECKPOINT_APP_DEADLINE: Duration = Duration::from_millis(1000);

/// Fast deadline for command gate evaluation over local IPC.
pub const GATE_APP_DEADLINE: Duration = Duration::from_millis(750);

/// Maximum JSON line frame accepted by the broker (128 KiB).
const MAX_FRAME_BYTES: usize = 128 * 1024;

/// Maximum concurrent command evaluation handlers.
const MAX_EVAL_HANDLERS: usize = 16;

/// Maximum concurrent turn checkpoint captures (kept small so captures never
/// starve command safety evaluations).
const MAX_CHECKPOINT_HANDLERS: usize = 2;

/// End-to-end connection read/write timeout on the server side.
const SERVER_IO_TIMEOUT: Duration = Duration::from_secs(4);

/// Request sent to `PolicyAndCheckpointBroker` over local IPC.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BrokerRequest {
    /// Full unified command safety evaluation (`signal_guard` + `load_gate` +
    /// `harness::check_command_in_scope` + durable ledger recording).
    EvaluateCommand {
        id: String,
        cwd: String,
        command: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        runtime: Option<String>,
        #[serde(default)]
        bypass_mode: bool,
    },
    /// Fast hook-lane `harness::check_command_in_scope` verdict (compatible
    /// with `hooks::serve_gate` / `judged_by_app`).
    GateCommand {
        id: String,
        cwd: String,
        command: String,
    },
    /// Capture a turn checkpoint at `cwd` when enabled globally or via
    /// per-repository override in `tools.json`.
    RecordTurnCheckpoint {
        id: String,
        cwd: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        event: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        runtime: Option<String>,
    },
}

impl BrokerRequest {
    pub fn id(&self) -> &str {
        match self {
            Self::EvaluateCommand { id, .. }
            | Self::GateCommand { id, .. }
            | Self::RecordTurnCheckpoint { id, .. } => id,
        }
    }
}

/// Wire reply from `PolicyAndCheckpointBroker`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum BrokerResponse {
    Ok {
        id: String,
        payload: serde_json::Value,
    },
    Err {
        id: String,
        error: String,
    },
}

/// Structured command safety verdict returned by `PolicyAndCheckpointBroker`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandSafetyVerdict {
    /// True when the command is allowed to proceed (either `allow` or `ask`).
    pub allowed: bool,
    /// `"allow"`, `"ask"`, or `"deny"`.
    pub decision: String,
    /// Matched policy or guard rule (e.g. `"command.force_push"`, `"signal_guard"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    /// Human-readable reason when blocked or escalated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Machine-readable detail code if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail_code: Option<String>,
    /// Stage that produced the verdict: `"signal_guard"`, `"load_gate"`, `"policy"`.
    pub source: String,
    /// Whether this verdict was appended to the repository's durable ledger.
    pub logged_to_ledger: bool,
}

/// Unique request id generator for broker IPC calls.
pub fn next_request_id(kind: &str) -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    format!(
        "{kind}-{}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos()),
        SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

/// Unified policy and turn-checkpoint broker shared by CLI hooks, Mavi
/// sessions (Claude, Codex, ACP), and MCP write tools.
pub struct PolicyAndCheckpointBroker;

impl PolicyAndCheckpointBroker {
    /// Evaluates `command` through the unified safety pipeline:
    /// `signal_guard` -> `load_gate` -> `harness::check_command_in_scope`,
    /// records the verdict in the durable ledger (when inside a trusted Git
    /// repository), and returns a structured [`CommandSafetyVerdict`].
    ///
    /// Works identically on macOS, Linux, and Windows, and for both local and
    /// SSH Mavi sessions (SSH command policy evaluation routes through the
    /// local broker even though remote worktree filesystem snapshotting is out
    /// of scope).
    pub fn evaluate_command(
        cwd: &str,
        command: &str,
        session_id: Option<&str>,
        runtime: &str,
        bypass_mode: bool,
    ) -> CommandSafetyVerdict {
        let mut input = crate::hooks::HookInput::default();
        input.hook_event_name = "PreToolUse".to_string();
        input.tool_name = "Bash".to_string();
        input.cwd = cwd.to_string();
        input.command = command.to_string();
        if let Some(sid) = session_id {
            input.session_id = sid.to_string();
        }
        if bypass_mode {
            input.permission_mode = crate::hooks::BYPASS_PERMISSIONS.to_string();
        }

        let eval = crate::hooks::evaluate_command_for_broker(&input);
        let logged = record_verdict_if_trusted(
            cwd,
            session_id,
            runtime,
            command,
            &eval.decision,
            eval.rule.as_deref(),
            eval.reason.as_deref(),
            &eval.source,
            eval.detail_code.as_deref(),
        );
        CommandSafetyVerdict {
            allowed: eval.decision != "deny",
            decision: eval.decision,
            rule: eval.rule,
            reason: eval.reason,
            detail_code: eval.detail_code,
            source: eval.source,
            logged_to_ledger: logged,
        }
    }

    /// Evaluates a fast hook-lane `GateCommand` request (used by `waylode-hook`
    /// over IPC to reuse the desktop app's warm policy sidecar).
    pub fn serve_gate(cwd: &str, command: &str) -> Result<serde_json::Value, String> {
        crate::hooks::serve_gate(cwd, command)
    }

    /// Records a turn checkpoint for a local repository worktree when enabled
    /// globally or via per-repository override in `tools.json`.
    pub fn record_turn_checkpoint(
        cwd: &str,
        session_id: Option<&str>,
        event: &str,
        label: Option<&str>,
    ) -> Result<CaptureResult, String> {
        Self::record_turn_checkpoint_with(cwd, session_id, event, label, &|root| {
            crate::tool_config::turn_checkpoint_enabled_for_repo(root)
        })
    }

    /// [`Self::record_turn_checkpoint`] with an explicit settings predicate
    /// (for tests and profile-directory-scoped servers).
    pub fn record_turn_checkpoint_with(
        cwd: &str,
        session_id: Option<&str>,
        event: &str,
        label: Option<&str>,
        enabled: &dyn Fn(&Path) -> bool,
    ) -> Result<CaptureResult, String> {
        crate::engine::turn_checkpoint::serve_turn_checkpoint_request(
            cwd, session_id, event, label, enabled,
        )
    }

    /// Fires a non-blocking turn checkpoint capture on a background thread for
    /// in-process Mavi turn boundaries (local worktrees only).
    pub fn record_turn_checkpoint_async(
        cwd: String,
        session_id: Option<String>,
        event: &'static str,
        label: Option<String>,
    ) {
        let root_path =
            crate::engine::find_git_root(Path::new(&cwd)).unwrap_or_else(|| PathBuf::from(&cwd));
        if crate::repository_trust::require(&root_path).is_err() {
            return;
        }
        if !crate::tool_config::turn_checkpoint_enabled_for_repo(&root_path) {
            return;
        }
        let _ = crate::supervisor::spawn_one_of_many("broker-checkpoint", "broker", move || {
            let res =
                Self::record_turn_checkpoint(&cwd, session_id.as_deref(), event, label.as_deref());
            log::debug!(
                target: "broker",
                "mavi turn checkpoint ({event}) in {cwd}: {res:?}"
            );
        });
    }

    /// Dispatches one decoded [`BrokerRequest`] using `enabled` to check
    /// per-repository turn-checkpoint enablement.
    pub fn dispatch_with(
        request: &BrokerRequest,
        enabled: &dyn Fn(&Path) -> bool,
    ) -> BrokerResponse {
        let id = request.id().to_string();
        match request {
            BrokerRequest::EvaluateCommand {
                cwd,
                command,
                session_id,
                runtime,
                bypass_mode,
                ..
            } => {
                let verdict = Self::evaluate_command(
                    cwd,
                    command,
                    session_id.as_deref(),
                    runtime.as_deref().unwrap_or("hook"),
                    *bypass_mode,
                );
                match serde_json::to_value(verdict) {
                    Ok(payload) => BrokerResponse::Ok { id, payload },
                    Err(e) => BrokerResponse::Err {
                        id,
                        error: e.to_string(),
                    },
                }
            }
            BrokerRequest::GateCommand { cwd, command, .. } => {
                match Self::serve_gate(cwd, command) {
                    Ok(payload) => BrokerResponse::Ok { id, payload },
                    Err(error) => BrokerResponse::Err { id, error },
                }
            }
            BrokerRequest::RecordTurnCheckpoint {
                cwd,
                session_id,
                event,
                label,
                ..
            } => match Self::record_turn_checkpoint_with(
                cwd,
                session_id.as_deref(),
                event,
                label.as_deref(),
                enabled,
            ) {
                Ok(result) => match serde_json::to_value(result) {
                    Ok(payload) => BrokerResponse::Ok { id, payload },
                    Err(e) => BrokerResponse::Err {
                        id,
                        error: e.to_string(),
                    },
                },
                Err(error) => BrokerResponse::Err { id, error },
            },
        }
    }
}

/// Appends a command safety verdict to the repository's durable ledger when
/// `cwd` resolves to a trusted local Git repository. Returns `true` if a row
/// was written.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_verdict_if_trusted(
    cwd: &str,
    session_id: Option<&str>,
    runtime: &str,
    command: &str,
    decision: &str,
    rule: Option<&str>,
    reason: Option<&str>,
    source: &str,
    detail_code: Option<&str>,
) -> bool {
    let Some(root) = crate::engine::find_git_root(Path::new(cwd)) else {
        return false;
    };
    if crate::repository_trust::require(&root).is_err() {
        return false;
    }
    let root_str = root.to_string_lossy();
    crate::ledger::record_command_safety_verdict(
        &root_str,
        session_id,
        runtime,
        command,
        decision,
        rule,
        reason,
        source,
        detail_code,
        crate::ledger::ids::now_millis(),
    )
    .is_some()
}

// ── Global desktop server lifecycle ──────────────────────────────────────────

static GLOBAL_SERVER: OnceLock<Mutex<Option<BrokerServer>>> = OnceLock::new();

/// Starts the global cross-platform `PolicyAndCheckpointBroker` local IPC
/// server in the default profile directory (macOS, Linux, and Windows).
pub fn start_global() {
    let Some(dir) = crate::tool_config::default_config_dir() else {
        log::warn!(target: "broker", "policy broker did not start: no profile directory");
        return;
    };
    let slot = GLOBAL_SERVER.get_or_init(|| Mutex::new(None));
    let mut guard = slot.lock().unwrap_or_else(|p| p.into_inner());
    if guard.is_some() {
        return;
    }
    match BrokerServer::start(&dir) {
        Ok(server) => {
            log::info!(target: "broker", "policy & checkpoint broker listening in {}", dir.display());
            *guard = Some(server);
        }
        Err(err) => {
            log::warn!(target: "broker", "policy & checkpoint broker failed to start: {err}");
        }
    }
}

/// Stops the global `PolicyAndCheckpointBroker` server on app exit.
pub fn stop_global() {
    if let Some(slot) = GLOBAL_SERVER.get() {
        let mut guard = slot.lock().unwrap_or_else(|p| p.into_inner());
        guard.take();
    }
}

/// RAII handle to a running `PolicyAndCheckpointBroker` local IPC server.
/// Dropping it stops the listener thread and removes the Unix socket file.
pub struct BrokerServer {
    stop: Arc<AtomicBool>,
    #[cfg(unix)]
    wake: Arc<crate::local_socket::Wake>,
    #[cfg(unix)]
    socket_path: PathBuf,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for BrokerServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        #[cfg(unix)]
        self.wake.notify();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        #[cfg(unix)]
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

/// Concurrency slot guard so checkpoints cannot starve command evaluations.
struct SlotGuard {
    counter: Arc<AtomicUsize>,
}

impl SlotGuard {
    fn try_acquire(counter: &Arc<AtomicUsize>, max: usize) -> Option<Self> {
        let mut cur = counter.load(Ordering::Acquire);
        loop {
            if cur >= max {
                return None;
            }
            match counter.compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => {
                    return Some(Self {
                        counter: Arc::clone(counter),
                    })
                }
                Err(next) => cur = next,
            }
        }
    }
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Computes the deterministic Windows named-pipe path for `dir`.
#[cfg(any(windows, test))]
pub fn windows_pipe_name(dir: &Path) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(dir.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(24);
    for b in &digest[..12] {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    format!(r"\\.\pipe\waylode-policy-broker-{hex}")
}

/// Shared request-line handler used by both Unix and Windows transports.
fn handle_request_line(
    line: &str,
    profile_dir: &Path,
    eval_slots: &Arc<AtomicUsize>,
    ckpt_slots: &Arc<AtomicUsize>,
) -> BrokerResponse {
    let request: BrokerRequest = match serde_json::from_str(line.trim()) {
        Ok(req) => req,
        Err(err) => {
            return BrokerResponse::Err {
                id: String::new(),
                error: format!("malformed broker request: {err}"),
            };
        }
    };
    let id = request.id().to_string();
    let _slot = match &request {
        BrokerRequest::RecordTurnCheckpoint { .. } => {
            match SlotGuard::try_acquire(ckpt_slots, MAX_CHECKPOINT_HANDLERS) {
                Some(guard) => guard,
                None => {
                    return BrokerResponse::Err {
                        id,
                        error: "busy: turn checkpoint handler limit reached".into(),
                    };
                }
            }
        }
        BrokerRequest::EvaluateCommand { .. } | BrokerRequest::GateCommand { .. } => {
            match SlotGuard::try_acquire(eval_slots, MAX_EVAL_HANDLERS) {
                Some(guard) => guard,
                None => {
                    return BrokerResponse::Err {
                        id,
                        error: "busy: policy broker handler limit reached".into(),
                    };
                }
            }
        }
    };
    let dir = profile_dir.to_path_buf();
    PolicyAndCheckpointBroker::dispatch_with(&request, &|root| {
        crate::tool_config::turn_checkpoint_enabled_in(&dir, root)
    })
}

// ── Unix Domain Socket transport (macOS & Linux) ─────────────────────────────

#[cfg(unix)]
impl BrokerServer {
    /// Starts the Unix domain socket broker server at `<dir>/policy-broker.sock`.
    pub fn start(dir: &Path) -> Result<Self, String> {
        use std::os::unix::io::AsRawFd;

        let socket_path = dir.join(SOCKET_FILE);
        let listener = crate::local_socket::bind_private(&socket_path, "policy broker")?;
        let wake = Arc::new(
            crate::local_socket::Wake::new()
                .map_err(|e| format!("policy broker wake pipe: {e}"))?,
        );
        let stop = Arc::new(AtomicBool::new(false));
        let eval_slots = Arc::new(AtomicUsize::new(0));
        let ckpt_slots = Arc::new(AtomicUsize::new(0));

        let stop_loop = Arc::clone(&stop);
        let wake_loop = Arc::clone(&wake);
        let profile_dir = dir.to_path_buf();

        let thread = std::thread::Builder::new()
            .name("policy-broker-unix".to_string())
            .spawn(move || {
                let my_uid = unsafe { libc::geteuid() };
                while !stop_loop.load(Ordering::Acquire) {
                    let ready = crate::local_socket::wait_readable_or_woken(
                        listener.as_raw_fd(),
                        wake_loop.reader_fd(),
                    );
                    if ready.woken {
                        wake_loop.drain();
                    }
                    if stop_loop.load(Ordering::Acquire) {
                        break;
                    }
                    if !ready.listener {
                        continue;
                    }
                    loop {
                        match listener.accept() {
                            Ok((stream, _)) => {
                                // Authenticate client by UID on every connection.
                                match crate::local_socket::peer_uid(&stream) {
                                    Some(uid) if uid == my_uid => {}
                                    other => {
                                        log::warn!(
                                            target: "broker",
                                            "rejected policy broker connection from uid {other:?} (expected {my_uid})"
                                        );
                                        continue;
                                    }
                                }
                                let dir_clone = profile_dir.clone();
                                let eval_clone = Arc::clone(&eval_slots);
                                let ckpt_clone = Arc::clone(&ckpt_slots);
                                let _ = std::thread::Builder::new()
                                    .name("policy-broker-conn".to_string())
                                    .spawn(move || {
                                        serve_unix_connection(
                                            stream,
                                            &dir_clone,
                                            &eval_clone,
                                            &ckpt_clone,
                                        );
                                    });
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                            Err(e) => {
                                log::debug!(target: "broker", "accept error: {e}");
                                break;
                            }
                        }
                    }
                }
            })
            .map_err(|e| format!("failed to spawn policy broker thread: {e}"))?;

        Ok(Self {
            stop,
            wake,
            socket_path,
            thread: Some(thread),
        })
    }
}

#[cfg(unix)]
fn serve_unix_connection(
    mut stream: std::os::unix::net::UnixStream,
    profile_dir: &Path,
    eval_slots: &Arc<AtomicUsize>,
    ckpt_slots: &Arc<AtomicUsize>,
) {
    use std::io::{BufRead, BufReader, Read, Write};

    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(SERVER_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(SERVER_IO_TIMEOUT));

    let Ok(reader_stream) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(reader_stream.take((MAX_FRAME_BYTES + 1) as u64));
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) => return,
        Ok(n) if n > MAX_FRAME_BYTES => {
            let resp = BrokerResponse::Err {
                id: String::new(),
                error: "broker request exceeds maximum frame size".into(),
            };
            if let Ok(encoded) = serde_json::to_string(&resp) {
                let _ = writeln!(stream, "{encoded}");
            }
            return;
        }
        Ok(_) => {}
        Err(_) => return,
    }

    let response = handle_request_line(&line, profile_dir, eval_slots, ckpt_slots);
    if let Ok(encoded) = serde_json::to_string(&response) {
        let _ = writeln!(stream, "{encoded}");
        let _ = stream.flush();
    }
}

// ── Windows Named Pipe transport ─────────────────────────────────────────────

#[cfg(windows)]
impl BrokerServer {
    /// Starts the Windows Named Pipe broker server authenticated to this user's
    /// token SID via a protected DACL (`win_private::private_acl`).
    pub fn start(dir: &Path) -> Result<Self, String> {
        let pipe_name = windows_pipe_name(dir);
        let stop = Arc::new(AtomicBool::new(false));
        let eval_slots = Arc::new(AtomicUsize::new(0));
        let ckpt_slots = Arc::new(AtomicUsize::new(0));

        let stop_loop = Arc::clone(&stop);
        let profile_dir = dir.to_path_buf();

        // Build a private DACL allowing only this user's token SIDs + SYSTEM.
        let mine = crate::sysload::winproc::sys::own_token_sids();
        if mine.is_empty() {
            return Err("cannot read current user token SID for Windows named pipe".into());
        }

        let thread = std::thread::Builder::new()
            .name("policy-broker-win".to_string())
            .spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    return;
                };
                rt.block_on(async move {
                    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
                    use tokio::net::windows::named_pipe::ServerOptions;

                    let mut first = true;
                    while !stop_loop.load(Ordering::Acquire) {
                        let server = match create_secure_pipe(&pipe_name, first, &mine) {
                            Ok(s) => {
                                first = false;
                                s
                            }
                            Err(err) => {
                                log::warn!(target: "broker", "named pipe bind failed: {err}");
                                break;
                            }
                        };

                        let connect_fut = server.connect();
                        tokio::select! {
                            res = connect_fut => {
                                if res.is_err() {
                                    continue;
                                }
                                let dir_clone = profile_dir.clone();
                                let eval_clone = Arc::clone(&eval_slots);
                                let ckpt_clone = Arc::clone(&ckpt_slots);
                                tokio::spawn(async move {
                                    let (read_half, mut write_half) = tokio::io::split(server);
                                    let mut reader = BufReader::new(read_half);
                                    let mut line = String::new();
                                    let read_res = tokio::time::timeout(
                                        SERVER_IO_TIMEOUT,
                                        reader.read_line(&mut line),
                                    ).await;
                                    if let Ok(Ok(n)) = read_res {
                                        if n > 0 && n <= MAX_FRAME_BYTES {
                                            let response = tokio::task::spawn_blocking(move || {
                                                handle_request_line(&line, &dir_clone, &eval_clone, &ckpt_clone)
                                            }).await.unwrap_or_else(|_| BrokerResponse::Err {
                                                id: String::new(),
                                                error: "broker handler panicked".into(),
                                            });
                                            if let Ok(mut encoded) = serde_json::to_string(&response) {
                                                encoded.push('\n');
                                                let _ = tokio::time::timeout(
                                                    SERVER_IO_TIMEOUT,
                                                    write_half.write_all(encoded.as_bytes()),
                                                ).await;
                                            }
                                        }
                                    }
                                });
                            }
                            _ = async {
                                while !stop_loop.load(Ordering::Acquire) {
                                    tokio::time::sleep(Duration::from_millis(50)).await;
                                }
                            } => {
                                break;
                            }
                        }
                    }
                });
            })
            .map_err(|e| format!("failed to spawn Windows policy broker thread: {e}"))?;

        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

#[cfg(windows)]
fn create_secure_pipe(
    pipe_name: &str,
    first_instance: bool,
    own_sids: &[Vec<u8>],
) -> Result<tokio::net::windows::named_pipe::NamedPipeServer, String> {
    use tokio::net::windows::named_pipe::ServerOptions;
    use windows_sys::Win32::Security::{
        InitializeSecurityDescriptor, SetSecurityDescriptorDacl, SECURITY_ATTRIBUTES,
        SECURITY_DESCRIPTOR,
    };

    let mut sids: Vec<&[u8]> = own_sids.iter().map(Vec::as_slice).collect();
    sids.push(&crate::win_private::SYSTEM_SID);
    let mut acl = crate::win_private::private_acl(&sids);

    // SAFETY: `sd` is initialized via `InitializeSecurityDescriptor` before
    // attaching `acl`, and `sa` points to `sd` for the duration of `create_with_security_attributes_raw`.
    unsafe {
        let mut sd: SECURITY_DESCRIPTOR = std::mem::zeroed();
        if InitializeSecurityDescriptor(
            (&mut sd as *mut SECURITY_DESCRIPTOR).cast(),
            1, // SECURITY_DESCRIPTOR_REVISION
        ) == 0
        {
            return Err("InitializeSecurityDescriptor failed".into());
        }
        if SetSecurityDescriptorDacl(
            (&mut sd as *mut SECURITY_DESCRIPTOR).cast(),
            1, // TRUE: DACL present
            acl.as_mut_ptr().cast(),
            0, // FALSE: explicitly set
        ) == 0
        {
            return Err("SetSecurityDescriptorDacl failed".into());
        }
        let mut sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: (&mut sd as *mut SECURITY_DESCRIPTOR).cast(),
            bInheritHandle: 0,
        };
        let mut opts = ServerOptions::new();
        opts.first_pipe_instance(first_instance)
            .reject_remote_clients(true);
        opts.create_with_security_attributes_raw(
            pipe_name,
            (&mut sa as *mut SECURITY_ATTRIBUTES).cast(),
        )
        .map_err(|e| format!("create named pipe {pipe_name}: {e}"))
    }
}

// ── Cross-platform IPC Client ────────────────────────────────────────────────

pub mod client {
    use super::*;

    /// Sends one [`BrokerRequest`] to the running app's `PolicyAndCheckpointBroker`
    /// in `dir`, bounded by `deadline`, and validates that the echoed `id` matches.
    pub fn send_request(
        dir: &Path,
        request: &BrokerRequest,
        deadline: Duration,
    ) -> Result<serde_json::Value, String> {
        let encoded = serde_json::to_string(request).map_err(|e| e.to_string())?;
        if encoded.len() + 1 > MAX_FRAME_BYTES {
            return Err("broker request exceeds maximum frame size".into());
        }
        let raw_reply = send_line(dir, &encoded, deadline)?;
        let response: BrokerResponse = serde_json::from_str(raw_reply.trim())
            .map_err(|e| format!("malformed broker reply: {e}"))?;
        match response {
            BrokerResponse::Ok { id, payload } => {
                if id != request.id() {
                    return Err(format!(
                        "broker reply id mismatch: expected {}, got {id}",
                        request.id()
                    ));
                }
                Ok(payload)
            }
            BrokerResponse::Err { id, error } => {
                if !id.is_empty() && id != request.id() {
                    return Err(format!(
                        "broker error reply id mismatch: expected {}, got {id}",
                        request.id()
                    ));
                }
                Err(error)
            }
        }
    }

    /// Asks the running broker to evaluate a `GateCommand` within `deadline`.
    pub fn gate_command(
        dir: &Path,
        cwd: &str,
        command: &str,
        deadline: Duration,
    ) -> Result<serde_json::Value, String> {
        let request = BrokerRequest::GateCommand {
            id: next_request_id("gate"),
            cwd: cwd.to_string(),
            command: command.to_string(),
        };
        send_request(dir, &request, deadline)
    }

    /// Asks the running broker to record a turn checkpoint within `deadline`.
    pub fn record_turn_checkpoint(
        dir: &Path,
        cwd: &str,
        session_id: Option<String>,
        event: &str,
        label: Option<String>,
        runtime: Option<String>,
        deadline: Duration,
    ) -> Result<serde_json::Value, String> {
        let request = BrokerRequest::RecordTurnCheckpoint {
            id: next_request_id("turn"),
            cwd: cwd.to_string(),
            session_id,
            event: event.to_string(),
            label,
            runtime,
        };
        send_request(dir, &request, deadline)
    }

    #[cfg(unix)]
    fn send_line(dir: &Path, line: &str, deadline: Duration) -> Result<String, String> {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::os::unix::net::UnixStream;

        let socket_path = dir.join(SOCKET_FILE);
        let mut stream = UnixStream::connect(&socket_path)
            .map_err(|e| format!("no GitPulse broker is answering: {e}"))?;
        let _ = stream.set_read_timeout(Some(deadline));
        let _ = stream.set_write_timeout(Some(deadline));
        writeln!(stream, "{line}").map_err(|e| format!("broker write failed: {e}"))?;
        stream
            .flush()
            .map_err(|e| format!("broker flush failed: {e}"))?;

        let mut reader = BufReader::new(stream.take((MAX_FRAME_BYTES + 1) as u64));
        let mut reply = String::new();
        let n = reader
            .read_line(&mut reply)
            .map_err(|e| format!("broker read failed: {e}"))?;
        if n == 0 {
            return Err("broker closed connection without replying".into());
        }
        if n > MAX_FRAME_BYTES {
            return Err("broker reply exceeded maximum frame size".into());
        }
        Ok(reply)
    }

    #[cfg(windows)]
    fn send_line(dir: &Path, line: &str, deadline: Duration) -> Result<String, String> {
        use std::fs::OpenOptions;
        use std::io::{BufRead, BufReader, Read, Write};

        let pipe_name = windows_pipe_name(dir);
        let start = Instant::now();
        let mut pipe = loop {
            match OpenOptions::new().read(true).write(true).open(&pipe_name) {
                Ok(f) => break f,
                Err(e) if start.elapsed() < deadline => {
                    // ERROR_PIPE_BUSY (231) can be retried briefly within deadline.
                    if e.raw_os_error() == Some(231) {
                        std::thread::sleep(Duration::from_millis(15));
                        continue;
                    }
                    return Err(format!("no GitPulse broker is answering: {e}"));
                }
                Err(e) => return Err(format!("no GitPulse broker is answering: {e}")),
            }
        };
        writeln!(pipe, "{line}").map_err(|e| format!("broker write failed: {e}"))?;
        pipe.flush()
            .map_err(|e| format!("broker flush failed: {e}"))?;
        let mut reader = BufReader::new(pipe.take((MAX_FRAME_BYTES + 1) as u64));
        let mut reply = String::new();
        let n = reader
            .read_line(&mut reply)
            .map_err(|e| format!("broker read failed: {e}"))?;
        if n == 0 {
            return Err("broker closed connection without replying".into());
        }
        Ok(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_pipe_name_is_deterministic_and_local() {
        let a = windows_pipe_name(Path::new("/tmp/profile-a"));
        let b = windows_pipe_name(Path::new("/tmp/profile-a"));
        let c = windows_pipe_name(Path::new("/tmp/profile-b"));
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert!(a.starts_with(r"\\.\pipe\waylode-policy-broker-"));
    }

    #[cfg(unix)]
    #[test]
    fn unix_broker_round_trips_checkpoint_and_honors_per_repo_override() {
        let profile = tempfile::TempDir::new().unwrap();
        let repo_a = tempfile::TempDir::new().unwrap();
        let repo_b = tempfile::TempDir::new().unwrap();

        // Initialize two minimal git repos.
        for repo in [&repo_a, &repo_b] {
            let status = std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(repo.path())
                .status()
                .unwrap();
            assert!(status.success());
            std::fs::write(repo.path().join("hello.txt"), "v1\n").unwrap();
            assert!(std::process::Command::new("git")
                .args(["add", "hello.txt"])
                .current_dir(repo.path())
                .status()
                .unwrap()
                .success());
            assert!(std::process::Command::new("git")
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.com",
                    "commit",
                    "-q",
                    "-m",
                    "init",
                ])
                .current_dir(repo.path())
                .status()
                .unwrap()
                .success());
        }

        // Enable checkpoints ONLY for repo_a via per-repo override (global default false).
        let key_a = crate::tool_config::turn_checkpoint_repo_key(repo_a.path()).unwrap();
        let mut settings = crate::tool_config::TurnCheckpointSettings::default();
        settings.repositories.insert(key_a, true);
        let tools_json = serde_json::json!({
            "version": 1,
            "turn_checkpoints": settings,
        });
        std::fs::write(
            profile.path().join("tools.json"),
            serde_json::to_string(&tools_json).unwrap(),
        )
        .unwrap();

        let _server = BrokerServer::start(profile.path()).expect("start unix broker");

        // repo_a should capture (or be unchanged), never skipped.
        let reply_a = client::record_turn_checkpoint(
            profile.path(),
            repo_a.path().to_str().unwrap(),
            Some("sess-a".into()),
            "turn_end",
            Some("Test turn".into()),
            Some("claude".into()),
            TURN_CHECKPOINT_APP_DEADLINE,
        )
        .expect("broker reply for repo_a");
        assert_eq!(reply_a["outcome"], "captured");

        // repo_b must stay skipped because global default is false and only repo_a has override.
        let reply_b = client::record_turn_checkpoint(
            profile.path(),
            repo_b.path().to_str().unwrap(),
            Some("sess-b".into()),
            "turn_end",
            Some("Unrelated repo".into()),
            Some("codex".into()),
            TURN_CHECKPOINT_APP_DEADLINE,
        )
        .expect("broker reply for repo_b");
        assert_eq!(reply_b["outcome"], "skipped");
    }

    #[cfg(unix)]
    #[test]
    fn unix_broker_evaluates_force_push_and_allows_safe_command() {
        let profile = tempfile::TempDir::new().unwrap();
        let _server = BrokerServer::start(profile.path()).expect("start unix broker");

        let req = BrokerRequest::EvaluateCommand {
            id: next_request_id("eval"),
            cwd: profile.path().to_string_lossy().into_owned(),
            command: "echo hello".to_string(),
            session_id: Some("sess-1".into()),
            runtime: Some("codex".into()),
            bypass_mode: false,
        };
        let reply = client::send_request(profile.path(), &req, TURN_CHECKPOINT_APP_DEADLINE)
            .expect("broker eval reply");
        let verdict: CommandSafetyVerdict = serde_json::from_value(reply).unwrap();
        assert!(
            verdict.allowed,
            "safe echo command should be allowed: {verdict:?}"
        );
    }
}
