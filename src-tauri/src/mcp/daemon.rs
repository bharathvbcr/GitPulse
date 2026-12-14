//! Shared local MCP daemon (`waylode-mcp --daemon`) and thin single-threaded
//! stdio shim (default `waylode-mcp` mode).
//!
//! Moving tool execution, catalog storage, watchdog, signal handling, and
//! stderr logging into one user-scoped daemon behind a 1-thread `poll(2)` stdio
//! shim cuts idle OS threads from 6 per agent session to 1 per shim plus a
//! fixed daemon pool, while preserving per-session `Era`, caller metadata,
//! bounded write timeouts, binary-upgrade draining, and standalone fallback.

use std::io;
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{Era, JsonRpcRequest, JsonRpcResponse, SessionContext, MAX_FRAME_BYTES};

/// Wire protocol version between stdio shim and shared MCP daemon.
pub const DAEMON_PROTOCOL_VERSION: u32 = 1;

/// Opt-in environment flag to bypass the shared daemon and run standalone stdio.
pub const STANDALONE_ENV: &str = "WAYLODE_MCP_STANDALONE";
/// Legacy spelling for [`STANDALONE_ENV`].
pub const LEGACY_STANDALONE_ENV: &str = "GITPULSE_MCP_STANDALONE";

/// Explicit socket path override (primarily for hermetic tests and custom setups).
pub const SOCKET_ENV: &str = "WAYLODE_MCP_SOCKET";
/// Explicit directory for the daemon socket and lock file.
pub const DAEMON_DIR_ENV: &str = "WAYLODE_MCP_DAEMON_DIR";
/// Idle exit timeout for the shared daemon when zero shims remain connected.
pub const DAEMON_IDLE_ENV: &str = "WAYLODE_MCP_DAEMON_IDLE_MS";
/// Bounded reusable worker pool size in the shared daemon (clamped 1..=32).
pub const DAEMON_WORKERS_ENV: &str = "WAYLODE_MCP_DAEMON_WORKERS";

/// Default idle exit timeout when zero shims are connected (60 seconds).
pub const DEFAULT_DAEMON_IDLE: Duration = Duration::from_secs(60);
/// Default reusable worker pool size in the shared daemon.
pub const DEFAULT_DAEMON_WORKERS: usize = 8;
const MAX_DAEMON_WORKERS: usize = 32;

/// Maximum concurrent in-flight worker requests per session.
pub const MAX_IN_FLIGHT_PER_SESSION: usize = 32;

const MAX_RESPONSE_ENV: &str = "WAYLODE_MCP_MAX_RESPONSE_BYTES";
const LEGACY_MAX_RESPONSE_ENV: &str = "GITPULSE_MCP_MAX_RESPONSE_BYTES";
const DEFAULT_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT_ENV: &str = "WAYLODE_MCP_WRITE_TIMEOUT_MS";
const LEGACY_WRITE_TIMEOUT_ENV: &str = "GITPULSE_MCP_WRITE_TIMEOUT_MS";
const DEFAULT_CALL_BUDGET: Duration = Duration::from_millis(super::DEFAULT_CALL_BUDGET_MS);
const DEFAULT_IDLE_POLL: Duration = Duration::from_secs(2);
const IDLE_POLL_ENV: &str = "WAYLODE_MCP_IDLE_POLL_MS";
const MAX_ENV_WINDOW: Duration = Duration::from_secs(10 * 60);

/// Returns true when the caller explicitly requested standalone stdio mode.
pub fn standalone_requested() -> bool {
    crate::env_compat::is_truthy_compat(STANDALONE_ENV, LEGACY_STANDALONE_ENV)
}

fn millis_from_env(primary: &str, legacy: &str) -> Option<Duration> {
    crate::env_compat::var_compat(primary, legacy)
        .and_then(|raw| raw.parse::<u64>().ok())
        .filter(|ms| *ms > 0)
        .map(|ms| Duration::from_millis(ms).min(MAX_ENV_WINDOW))
}

pub fn call_budget() -> Duration {
    millis_from_env(super::CALL_BUDGET_ENV, super::LEGACY_CALL_BUDGET_ENV)
        .unwrap_or(DEFAULT_CALL_BUDGET)
}

pub fn write_timeout() -> Duration {
    millis_from_env(WRITE_TIMEOUT_ENV, LEGACY_WRITE_TIMEOUT_ENV).unwrap_or(DEFAULT_WRITE_TIMEOUT)
}

pub fn response_cap() -> usize {
    crate::env_compat::var_compat(MAX_RESPONSE_ENV, LEGACY_MAX_RESPONSE_ENV)
        .and_then(|raw| raw.parse::<usize>().ok())
        .filter(|bytes| *bytes > 0)
        .map_or(MAX_FRAME_BYTES, |bytes| bytes.min(MAX_FRAME_BYTES))
}

pub fn idle_poll_interval() -> Duration {
    millis_from_env(IDLE_POLL_ENV, "GITPULSE_MCP_IDLE_POLL_MS")
        .map(|d| d.max(Duration::from_millis(50)))
        .unwrap_or(DEFAULT_IDLE_POLL)
}

pub fn daemon_idle_timeout(cli_override_ms: Option<u64>) -> Duration {
    if let Some(ms) = cli_override_ms.filter(|ms| *ms > 0) {
        return Duration::from_millis(ms).min(MAX_ENV_WINDOW);
    }
    std::env::var(DAEMON_IDLE_ENV)
        .ok()
        .and_then(|raw| raw.parse::<u64>().ok())
        .filter(|ms| *ms > 0)
        .map(|ms| Duration::from_millis(ms).min(MAX_ENV_WINDOW))
        .unwrap_or(DEFAULT_DAEMON_IDLE)
}

fn daemon_worker_limit() -> usize {
    std::env::var(DAEMON_WORKERS_ENV)
        .ok()
        .and_then(|raw| raw.parse::<usize>().ok())
        .filter(|n| *n > 0)
        .map(|n| n.min(MAX_DAEMON_WORKERS))
        .unwrap_or(DEFAULT_DAEMON_WORKERS)
}

/// First line sent by a stdio shim immediately after connecting to the daemon.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShimHello {
    #[serde(rename = "type")]
    pub kind: String,
    pub protocol: u32,
    pub context: SessionContext,
    pub call_budget_ms: u64,
    pub write_timeout_ms: u64,
    pub max_response_bytes: usize,
}

/// First line replied by the daemon once peer UID and protocol are verified.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonAck {
    #[serde(rename = "type")]
    pub kind: String,
    pub protocol: u32,
    pub daemon_pid: u32,
}

/// Identity of the running binary on disk, used to detect upgrades/replacement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinaryIdentity {
    path: PathBuf,
    modified: Option<std::time::SystemTime>,
    len: u64,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

impl BinaryIdentity {
    pub fn from_path(path: PathBuf) -> Option<Self> {
        let meta = std::fs::metadata(&path).ok()?;
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Some(Self {
            path,
            modified: meta.modified().ok(),
            len: meta.len(),
            #[cfg(unix)]
            dev: meta.dev(),
            #[cfg(unix)]
            ino: meta.ino(),
        })
    }

    pub fn current() -> Option<Self> {
        let exe = std::env::current_exe().ok()?;
        Self::from_path(exe)
    }

    pub fn changed_on_disk(&self) -> bool {
        let Ok(meta) = std::fs::metadata(&self.path) else {
            return true;
        };
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        let same_mtime = meta.modified().ok() == self.modified;
        let same_len = meta.len() == self.len;
        #[cfg(unix)]
        let same_inode = meta.dev() == self.dev && meta.ino() == self.ino;
        #[cfg(not(unix))]
        let same_inode = true;
        !(same_mtime && same_len && same_inode)
    }
}

/// Tracks whether the parent process that spawned this shim has exited.
#[derive(Debug, Clone, Copy)]
pub struct ParentWatcher {
    #[cfg(unix)]
    initial_ppid: i32,
    #[cfg(unix)]
    initial_start_us: Option<u64>,
}

#[cfg(target_os = "macos")]
fn probe_parent_start_us(pid: i32) -> Option<u64> {
    let size = std::mem::size_of::<libc::proc_bsdinfo>();
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let written = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size as i32,
        )
    };
    if usize::try_from(written).ok() != Some(size) {
        return None;
    }
    let info = unsafe { info.assume_init() };
    Some(
        info.pbi_start_tvsec
            .saturating_mul(1_000_000)
            .saturating_add(info.pbi_start_tvusec),
    )
}

#[cfg(target_os = "linux")]
fn probe_parent_start_us(pid: i32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_comm = stat.rsplit_once(") ")?.1;
    after_comm.split_whitespace().nth(19)?.parse::<u64>().ok()
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
fn probe_parent_start_us(_pid: i32) -> Option<u64> {
    None
}

impl ParentWatcher {
    pub fn current() -> Self {
        #[cfg(unix)]
        {
            let initial_ppid = unsafe { libc::getppid() };
            let initial_start_us = if initial_ppid > 1 {
                probe_parent_start_us(initial_ppid)
            } else {
                None
            };
            Self {
                initial_ppid,
                initial_start_us,
            }
        }
        #[cfg(not(unix))]
        {
            Self {}
        }
    }

    pub fn parent_died(&self) -> bool {
        #[cfg(unix)]
        {
            if self.initial_ppid <= 1 {
                return false;
            }
            let now_ppid = unsafe { libc::getppid() };
            if now_ppid != self.initial_ppid {
                return true;
            }
            let alive = unsafe { libc::kill(self.initial_ppid, 0) } == 0
                || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH);
            if !alive {
                return true;
            }
            if let Some(expected_start) = self.initial_start_us {
                if let Some(now_start) = probe_parent_start_us(self.initial_ppid) {
                    if now_start != expected_start {
                        return true;
                    }
                }
            }
            false
        }
        #[cfg(not(unix))]
        {
            false
        }
    }
}

/// Recover the `id` from a JSON-RPC message that failed struct deserialization.
pub fn malformed_jsonrpc(line: &str) -> Option<JsonRpcResponse> {
    match serde_json::from_str::<Value>(line) {
        Err(error) => Some(super::err(
            Value::Null,
            -32700,
            format!("Parse error: {error}"),
            None,
        )),
        Ok(value) => {
            if value.is_array() {
                return Some(super::err(
                    Value::Null,
                    -32600,
                    "Invalid Request: JSON-RPC batching is not supported; send one message per line",
                    None,
                ));
            }
            let id = value.get("id").cloned().unwrap_or(Value::Null);
            if id.is_null() && value.get("id").is_none() {
                log::warn!(target: "mcp", "dropped a malformed notification");
                return None;
            }
            Some(super::err(
                id,
                -32600,
                "Invalid Request: message does not match the JSON-RPC request schema",
                Some(json!({
                    "expected": ["jsonrpc", "id", "method"],
                })),
            ))
        }
    }
}

/// Outcome of attempting to run the thin stdio shim against the shared daemon.
pub enum ShimOutcome {
    /// Connected to the daemon and served the session until exit with `code`.
    Served(i32),
    /// Could not reach or start a daemon; caller should fall back to standalone.
    Fallback(String),
}

#[cfg(not(unix))]
pub fn run_shim() -> ShimOutcome {
    ShimOutcome::Fallback("shared MCP daemon is currently Unix-only".to_string())
}

#[cfg(not(unix))]
pub fn run_daemon(_socket_override: Option<PathBuf>, _idle_ms: Option<u64>) -> i32 {
    eprintln!("waylode-mcp: --daemon mode is currently supported on Unix only");
    1
}

#[cfg(unix)]
pub use unix_impl::{default_socket_path, run_daemon, run_shim};

#[cfg(unix)]
mod unix_impl {
    use super::*;
    use std::collections::{HashMap, VecDeque};
    use std::fs::{File, OpenOptions};
    use std::io::{Read, Write};
    use std::net::Shutdown;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::os::unix::io::AsRawFd;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::os::unix::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Instant;

    use crate::local_socket;
    use crate::mcp::{self, Accepted, Ready};
    use crate::procguard::LockedSpawn;

    const SOCKET_NAME: &str = "mcp-v1.sock";
    const LOCK_NAME: &str = "mcp-v1.lock";
    const SHIM_BUF_CAP: usize = 64 * 1024;
    const STDOUT_CHUNK: usize = 4096;
    const CONNECT_WAIT_DEADLINE: Duration = Duration::from_secs(5);
    const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
    const WATCHDOG_IDLE_RECHECK: Duration = Duration::from_secs(30);
    const DRAIN_GRACE: Duration = Duration::from_millis(100);

    type SessionId = u64;

    /// Resolves the user-private socket path for the shared MCP daemon.
    pub fn default_socket_path() -> Result<PathBuf, String> {
        let limit = local_socket::max_path_bytes();
        if let Some(explicit) = std::env::var_os(SOCKET_ENV).filter(|v| !v.is_empty()) {
            let path = PathBuf::from(explicit);
            if path.as_os_str().len() > limit {
                return Err(format!(
                    "{SOCKET_ENV} exceeds Unix socket path limit ({limit} bytes): {}",
                    path.display()
                ));
            }
            return Ok(path);
        }
        if let Some(dir) = std::env::var_os(DAEMON_DIR_ENV).filter(|v| !v.is_empty()) {
            let path = PathBuf::from(dir).join(SOCKET_NAME);
            if path.as_os_str().len() > limit {
                return Err(format!(
                    "{DAEMON_DIR_ENV} socket exceeds Unix socket path limit ({limit} bytes): {}",
                    path.display()
                ));
            }
            return Ok(path);
        }
        // Prefer XDG_RUNTIME_DIR when it exists and is owned by us (standard on Linux).
        let uid = unsafe { libc::geteuid() };
        if let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
            let candidate_dir = PathBuf::from(runtime_dir).join("waylode");
            let candidate = candidate_dir.join(SOCKET_NAME);
            if candidate.as_os_str().len() <= limit
                && std::fs::symlink_metadata(candidate_dir.parent().unwrap_or(&candidate_dir))
                    .is_ok_and(|m| m.uid() == uid)
            {
                return Ok(candidate);
            }
        }
        // Next prefer Waylode's config directory (respects hermetic XDG_CONFIG_HOME / HOME).
        if let Some(config_dir) = crate::tool_config::default_config_dir() {
            let candidate = config_dir.join("mcp").join(SOCKET_NAME);
            if candidate.as_os_str().len() <= limit {
                return Ok(candidate);
            }
        }
        // Fallback for very long HOME paths (macOS sun_path is 104 bytes).
        let fallback = std::env::temp_dir()
            .join(format!("waylode-mcp-{uid}"))
            .join(SOCKET_NAME);
        if fallback.as_os_str().len() <= limit {
            return Ok(fallback);
        }
        Err(format!(
            "cannot construct a Unix socket path within {limit} bytes"
        ))
    }

    fn lock_path_for(socket_path: &Path) -> PathBuf {
        socket_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(LOCK_NAME)
    }

    /// Exclusive advisory `flock` guard released on drop via `LOCK_UN`.
    struct SpawnLock {
        file: File,
    }

    impl SpawnLock {
        fn acquire(path: &Path) -> io::Result<Self> {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(path)?;
            loop {
                let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
                if rc == 0 {
                    return Ok(Self { file });
                }
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
        }
    }

    impl Drop for SpawnLock {
        fn drop(&mut self) {
            unsafe {
                libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
            }
        }
    }

    /// Sleeps briefly using `poll(2)` without touching `std::thread::sleep`.
    fn poll_pause(duration: Duration) {
        let ms = i32::try_from(duration.as_millis()).unwrap_or(i32::MAX);
        unsafe {
            libc::poll(std::ptr::null_mut(), 0, ms);
        }
    }

    /// Appends a single synchronous lifecycle note to `waylode-mcp.log` when a
    /// custom log directory is configured, using zero extra threads.
    fn shim_note_log(message: &str) {
        let Some(dir) = crate::env_compat::var_compat(
            crate::logging::LOG_DIR_ENV,
            crate::logging::LEGACY_LOG_DIR_ENV,
        )
        .filter(|s| !s.is_empty()) else {
            return;
        };
        let path = PathBuf::from(dir).join("waylode-mcp.log");
        if let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(path)
        {
            let _ = writeln!(file, "[mcp-shim] {message}");
        }
    }

    fn spawn_daemon_process(socket_path: &Path) -> Result<(), String> {
        let exe = std::env::current_exe()
            .map_err(|e| format!("cannot resolve waylode-mcp executable: {e}"))?;
        let mut command = Command::new(&exe);
        command
            .arg("--daemon")
            .arg("--socket")
            .arg(socket_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // Detach the daemon into its own session so a host killing a shim's
        // process group never terminates the shared daemon serving siblings.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        // Spawn under the inheritance lock; intentionally not registered with
        // procguard so this shim's exit never reaps the shared daemon.
        let _child = command
            .spawn_locked()
            .map_err(|e| format!("failed to spawn waylode-mcp --daemon: {e}"))?;
        Ok(())
    }

    fn connect_or_spawn(socket_path: &Path) -> Result<UnixStream, String> {
        // Fast path: daemon already running.
        if let Ok(stream) = UnixStream::connect(socket_path) {
            return Ok(stream);
        }
        let dir = socket_path
            .parent()
            .ok_or_else(|| format!("socket path has no parent: {}", socket_path.display()))?;
        local_socket::private_dir(dir)?;
        let lock_path = lock_path_for(socket_path);
        let _lock = SpawnLock::acquire(&lock_path)
            .map_err(|e| format!("failed to lock {}: {e}", lock_path.display()))?;

        // Double-check after acquiring the spawn lock.
        if let Ok(stream) = UnixStream::connect(socket_path) {
            return Ok(stream);
        }

        spawn_daemon_process(socket_path)?;

        let deadline = Instant::now() + CONNECT_WAIT_DEADLINE;
        loop {
            match UnixStream::connect(socket_path) {
                Ok(stream) => return Ok(stream),
                Err(err) if Instant::now() >= deadline => {
                    return Err(format!(
                        "daemon did not start listening at {} within {}s: {err}",
                        socket_path.display(),
                        CONNECT_WAIT_DEADLINE.as_secs()
                    ));
                }
                Err(_) => poll_pause(Duration::from_millis(20)),
            }
        }
    }

    fn perform_handshake(stream: &mut UnixStream, hello: &ShimHello) -> Result<DaemonAck, String> {
        let mut line = serde_json::to_string(hello)
            .map_err(|e| format!("failed to serialize shim handshake: {e}"))?;
        line.push('\n');
        stream
            .set_write_timeout(Some(HANDSHAKE_TIMEOUT))
            .map_err(|e| e.to_string())?;
        stream
            .set_read_timeout(Some(HANDSHAKE_TIMEOUT))
            .map_err(|e| e.to_string())?;
        stream
            .write_all(line.as_bytes())
            .map_err(|e| format!("failed writing handshake: {e}"))?;

        // Read the single NDJSON ack line byte-by-byte (it is < 128 bytes) so
        // we never over-read subsequent JSON-RPC responses into a BufReader.
        let mut ack_bytes = Vec::with_capacity(128);
        let mut byte = [0u8; 1];
        loop {
            match stream.read(&mut byte) {
                Ok(0) => return Err("daemon closed connection before handshake ack".to_string()),
                Ok(_) => {
                    if byte[0] == b'\n' {
                        break;
                    }
                    ack_bytes.push(byte[0]);
                    if ack_bytes.len() > 4096 {
                        return Err("daemon handshake ack exceeded 4096 bytes".to_string());
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(format!("failed reading daemon handshake ack: {e}")),
            }
        }
        let ack: DaemonAck = serde_json::from_slice(&ack_bytes)
            .map_err(|e| format!("invalid daemon handshake ack: {e}"))?;
        if ack.protocol != DAEMON_PROTOCOL_VERSION {
            return Err(format!(
                "daemon protocol mismatch: expected {DAEMON_PROTOCOL_VERSION}, got {}",
                ack.protocol
            ));
        }
        stream.set_write_timeout(None).map_err(|e| e.to_string())?;
        stream.set_read_timeout(None).map_err(|e| e.to_string())?;
        Ok(ack)
    }

    fn connect_and_handshake(socket_path: &Path, hello: &ShimHello) -> Result<UnixStream, String> {
        let mut last_err = String::new();
        for _ in 0..5 {
            match connect_or_spawn(socket_path) {
                Ok(mut stream) => match perform_handshake(&mut stream, hello) {
                    Ok(_ack) => return Ok(stream),
                    Err(e) => {
                        // Daemon may have been draining due to binary upgrade;
                        // pause briefly and retry connect/spawn.
                        last_err = e;
                        poll_pause(Duration::from_millis(30));
                    }
                },
                Err(e) => {
                    last_err = e;
                    break;
                }
            }
        }
        Err(last_err)
    }

    /// Runs the thin single-threaded stdio shim against the shared daemon.
    pub fn run_shim() -> ShimOutcome {
        let socket_path = match default_socket_path() {
            Ok(path) => path,
            Err(reason) => return ShimOutcome::Fallback(reason),
        };
        let write_timeout = write_timeout();
        let idle_poll = idle_poll_interval();
        let parent = ParentWatcher::current();
        let hello = ShimHello {
            kind: "waylode_mcp_shim_hello".to_string(),
            protocol: DAEMON_PROTOCOL_VERSION,
            context: SessionContext::capture_current(),
            call_budget_ms: u64::try_from(call_budget().as_millis()).unwrap_or(u64::MAX),
            write_timeout_ms: u64::try_from(write_timeout.as_millis()).unwrap_or(u64::MAX),
            max_response_bytes: response_cap(),
        };

        let mut stream = match connect_and_handshake(&socket_path, &hello) {
            Ok(stream) => stream,
            Err(reason) => return ShimOutcome::Fallback(reason),
        };

        if let Err(e) = stream.set_nonblocking(true) {
            return ShimOutcome::Fallback(format!("set_nonblocking failed: {e}"));
        }

        // Ignore SIGPIPE so a closed stdout pipe returns EPIPE instead of
        // terminating abruptly before we log/close cleanly.
        unsafe {
            libc::signal(libc::SIGPIPE, libc::SIG_IGN);
        }

        let code = shim_proxy_loop(&mut stream, write_timeout, idle_poll, parent);
        ShimOutcome::Served(code)
    }

    fn shim_proxy_loop(
        stream: &mut UnixStream,
        write_timeout: Duration,
        idle_poll: Duration,
        parent: ParentWatcher,
    ) -> i32 {
        let stdin_fd = libc::STDIN_FILENO;
        let stdout_fd = libc::STDOUT_FILENO;
        let daemon_fd = stream.as_raw_fd();

        let mut to_daemon: VecDeque<u8> = VecDeque::new();
        let mut to_stdout: VecDeque<u8> = VecDeque::new();
        let mut stdin_eof = false;
        let mut daemon_write_closed = false;
        let mut daemon_eof = false;
        let mut stdout_stalled_since: Option<Instant> = None;
        let mut scratch = [0u8; 8192];

        loop {
            if daemon_eof && to_stdout.is_empty() {
                shim_note_log("stdin closed; exiting");
                return 0;
            }
            if stdin_eof && to_daemon.is_empty() && !daemon_write_closed {
                let _ = stream.shutdown(Shutdown::Write);
                daemon_write_closed = true;
            }

            // Compute poll timeout bounded by stdout write deadline and idle_poll.
            let mut timeout = idle_poll;
            if let Some(since) = stdout_stalled_since {
                let elapsed = since.elapsed();
                if elapsed >= write_timeout {
                    shim_note_log("stdout failed: client stalled past write timeout");
                    return 0;
                }
                timeout = timeout.min(write_timeout.saturating_sub(elapsed));
            }
            let timeout_ms = i32::try_from(timeout.as_millis().max(1)).unwrap_or(i32::MAX);

            let mut fds = [
                libc::pollfd {
                    fd: if !stdin_eof && to_daemon.len() < SHIM_BUF_CAP {
                        stdin_fd
                    } else {
                        -1
                    },
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: daemon_fd,
                    events: (if !daemon_eof && to_stdout.len() < SHIM_BUF_CAP {
                        libc::POLLIN
                    } else {
                        0
                    }) | (if !to_daemon.is_empty() && !daemon_write_closed {
                        libc::POLLOUT
                    } else {
                        0
                    }),
                    revents: 0,
                },
                libc::pollfd {
                    fd: if !to_stdout.is_empty() { stdout_fd } else { -1 },
                    events: libc::POLLOUT,
                    revents: 0,
                },
            ];

            let ready =
                unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };
            if ready < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                shim_note_log(&format!("stdin failed: poll error {err}"));
                return 1;
            }

            // Check stdout stall timeout first if stdout wasn't writable.
            if !to_stdout.is_empty() {
                let rev = fds[2].revents;
                if rev & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                    shim_note_log("stdout is closed; the client went away");
                    return 0;
                }
                if rev & libc::POLLOUT != 0 {
                    // Write at most PIPE_BUF (4096) bytes after POLLOUT so we
                    // never block even on a blocking stdout pipe descriptor.
                    let (front, _) = to_stdout.as_slices();
                    let to_write = front.len().min(STDOUT_CHUNK);
                    let written =
                        unsafe { libc::write(stdout_fd, front.as_ptr().cast(), to_write) };
                    if written > 0 {
                        to_stdout.drain(..(written as usize));
                        if to_stdout.is_empty() {
                            stdout_stalled_since = None;
                        } else {
                            stdout_stalled_since = Some(Instant::now());
                        }
                    } else if written < 0 {
                        let err = io::Error::last_os_error();
                        if err.kind() != io::ErrorKind::Interrupted
                            && err.kind() != io::ErrorKind::WouldBlock
                        {
                            shim_note_log(&format!("stdout failed: {err}"));
                            return 0;
                        }
                    }
                } else if let Some(since) = stdout_stalled_since {
                    if since.elapsed() >= write_timeout {
                        shim_note_log("stdout failed: client stalled past write timeout");
                        return 0;
                    }
                } else {
                    stdout_stalled_since = Some(Instant::now());
                }
            }

            // Read from stdin -> to_daemon.
            if fds[0].fd >= 0 && fds[0].revents != 0 {
                let rev = fds[0].revents;
                if rev & (libc::POLLIN | libc::POLLHUP) != 0 {
                    let n =
                        unsafe { libc::read(stdin_fd, scratch.as_mut_ptr().cast(), scratch.len()) };
                    if n == 0 {
                        stdin_eof = true;
                    } else if n > 0 {
                        to_daemon.extend(&scratch[..(n as usize)]);
                    } else {
                        let err = io::Error::last_os_error();
                        if err.kind() != io::ErrorKind::Interrupted
                            && err.kind() != io::ErrorKind::WouldBlock
                        {
                            shim_note_log(&format!("stdin failed: {err}"));
                            return 1;
                        }
                    }
                } else if rev & (libc::POLLERR | libc::POLLNVAL) != 0 {
                    stdin_eof = true;
                }
            }

            // Write to_daemon -> daemon socket.
            if !to_daemon.is_empty()
                && !daemon_write_closed
                && (fds[1].revents & libc::POLLOUT != 0)
            {
                let (front, _) = to_daemon.as_slices();
                match stream.write(front) {
                    Ok(0) => {
                        daemon_write_closed = true;
                        to_daemon.clear();
                    }
                    Ok(n) => {
                        to_daemon.drain(..n);
                    }
                    Err(e)
                        if e.kind() == io::ErrorKind::WouldBlock
                            || e.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => {
                        daemon_write_closed = true;
                        to_daemon.clear();
                    }
                }
            }

            // Read from daemon socket -> to_stdout.
            if !daemon_eof && (fds[1].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0)
            {
                match stream.read(&mut scratch) {
                    Ok(0) => {
                        daemon_eof = true;
                    }
                    Ok(n) => {
                        let was_empty = to_stdout.is_empty();
                        to_stdout.extend(&scratch[..n]);
                        if was_empty && !to_stdout.is_empty() {
                            stdout_stalled_since = Some(Instant::now());
                        }
                    }
                    Err(e)
                        if e.kind() == io::ErrorKind::WouldBlock
                            || e.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => {
                        daemon_eof = true;
                    }
                }
            }

            if ready == 0 && to_daemon.is_empty() && to_stdout.is_empty() && parent.parent_died() {
                shim_note_log("parent process exited; retiring cleanly");
                return 0;
            }
        }
    }

    // -----------------------------------------------------------------------
    // Shared daemon implementation
    // -----------------------------------------------------------------------

    struct OutboundMsg {
        session_id: SessionId,
        response: JsonRpcResponse,
    }

    struct OutboundInbox {
        queue: Mutex<VecDeque<OutboundMsg>>,
        wake: local_socket::Wake,
    }

    impl OutboundInbox {
        fn new() -> io::Result<Self> {
            Ok(Self {
                queue: Mutex::new(VecDeque::new()),
                wake: local_socket::Wake::new()?,
            })
        }

        fn push(&self, session_id: SessionId, response: JsonRpcResponse) {
            if let Ok(mut q) = self.queue.lock() {
                q.push_back(OutboundMsg {
                    session_id,
                    response,
                });
            }
            self.wake.notify();
        }

        fn drain_all(&self) -> Vec<OutboundMsg> {
            let Ok(mut q) = self.queue.lock() else {
                return Vec::new();
            };
            q.drain(..).collect()
        }
    }

    struct WatchPending {
        session_id: SessionId,
        deadline: Instant,
        answered: Arc<AtomicBool>,
        timeout_response: JsonRpcResponse,
    }

    #[derive(Default)]
    struct SharedWatchlist {
        queue: Mutex<Vec<WatchPending>>,
        changed: Condvar,
        stopped: AtomicBool,
    }

    impl SharedWatchlist {
        fn push(&self, entry: WatchPending) -> bool {
            let Ok(mut q) = self.queue.lock() else {
                return false;
            };
            q.push(entry);
            drop(q);
            self.changed.notify_one();
            true
        }

        fn stop(&self) {
            self.stopped.store(true, Ordering::Release);
            self.changed.notify_all();
        }
    }

    fn spawn_shared_watchdog(watchlist: Arc<SharedWatchlist>, inbox: Arc<OutboundInbox>) {
        let _ = crate::supervisor::spawn_service("mcp-watchdog", move || {
            let Ok(mut queue) = watchlist.queue.lock() else {
                return;
            };
            loop {
                if watchlist.stopped.load(Ordering::Acquire) {
                    return;
                }
                let now = Instant::now();
                let mut expired: Vec<(SessionId, JsonRpcResponse)> = Vec::new();
                queue.retain(|entry| {
                    if entry.answered.load(Ordering::Acquire) {
                        return false;
                    }
                    if now < entry.deadline {
                        return true;
                    }
                    if entry
                        .answered
                        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok()
                    {
                        expired.push((entry.session_id, entry.timeout_response.clone()));
                    }
                    false
                });
                if !expired.is_empty() {
                    drop(queue);
                    for (session_id, response) in expired {
                        log::warn!(
                            target: "mcp",
                            "abandoned a request past its budget: {}",
                            response.id
                        );
                        inbox.push(session_id, response);
                    }
                    queue = match watchlist.queue.lock() {
                        Ok(q) => q,
                        Err(_) => return,
                    };
                    continue;
                }
                let sleep = queue
                    .iter()
                    .map(|e| e.deadline.saturating_duration_since(now))
                    .min()
                    .unwrap_or(WATCHDOG_IDLE_RECHECK)
                    .min(WATCHDOG_IDLE_RECHECK);
                queue = match watchlist.changed.wait_timeout(queue, sleep) {
                    Ok((q, _)) => q,
                    Err(_) => return,
                };
            }
        });
    }

    struct WorkerJob {
        session_id: SessionId,
        context: SessionContext,
        ready: Ready,
        panicked: JsonRpcResponse,
        answered: Arc<AtomicBool>,
        session_in_flight: Arc<AtomicUsize>,
        total_in_flight: Arc<AtomicUsize>,
        inbox: Arc<OutboundInbox>,
    }

    struct FairQueueState {
        rr_order: VecDeque<SessionId>,
        queues: HashMap<SessionId, VecDeque<WorkerJob>>,
        active_per_session: HashMap<SessionId, usize>,
        spawned_workers: usize,
        idle_workers: usize,
        stopping: bool,
    }

    struct WorkerPool {
        max_workers: usize,
        state: Arc<(Mutex<FairQueueState>, Condvar)>,
    }

    impl WorkerPool {
        fn new(max_workers: usize) -> Self {
            Self {
                max_workers: max_workers.max(1),
                state: Arc::new((
                    Mutex::new(FairQueueState {
                        rr_order: VecDeque::new(),
                        queues: HashMap::new(),
                        active_per_session: HashMap::new(),
                        spawned_workers: 0,
                        idle_workers: 0,
                        stopping: false,
                    }),
                    Condvar::new(),
                )),
            }
        }

        fn submit(&self, job: WorkerJob) -> io::Result<()> {
            let (lock, cvar) = &*self.state;
            let mut state = lock
                .lock()
                .map_err(|_| io::Error::other("worker pool lock poisoned"))?;
            let sid = job.session_id;
            let entry = state.queues.entry(sid).or_default();
            let was_empty = entry.is_empty();
            entry.push_back(job);
            if was_empty {
                state.rr_order.push_back(sid);
            }
            let need_spawn = state.idle_workers == 0 && state.spawned_workers < self.max_workers;
            if need_spawn {
                state.spawned_workers += 1;
            }
            drop(state);
            if need_spawn {
                let shared = Arc::clone(&self.state);
                let spawned = crate::supervisor::spawn_one_of_many(
                    "mcp-daemon-worker",
                    "mcp daemon worker pool",
                    move || worker_loop(shared),
                );
                if let Err(err) = spawned {
                    if let Ok(mut s) = lock.lock() {
                        s.spawned_workers = s.spawned_workers.saturating_sub(1);
                    }
                    // If at least one worker already exists, it will drain the queue.
                    let has_workers = lock.lock().is_ok_and(|s| s.spawned_workers > 0);
                    if !has_workers {
                        return Err(err);
                    }
                }
            }
            cvar.notify_one();
            Ok(())
        }

        fn shutdown(&self) {
            let (lock, cvar) = &*self.state;
            if let Ok(mut state) = lock.lock() {
                state.stopping = true;
                cvar.notify_all();
            }
        }
    }

    fn pop_fair_job(state: &mut FairQueueState) -> Option<WorkerJob> {
        let count = state.rr_order.len();
        if count == 0 {
            return None;
        }
        // Choose the session in round-robin order with the fewest active workers
        // so one flooding session cannot starve sibling sessions.
        let mut best_pos = 0usize;
        let mut best_active = usize::MAX;
        for (idx, sid) in state.rr_order.iter().enumerate() {
            let active = state.active_per_session.get(sid).copied().unwrap_or(0);
            if active < best_active {
                best_active = active;
                best_pos = idx;
                if active == 0 {
                    break;
                }
            }
        }
        let sid = state.rr_order.remove(best_pos)?;
        let queue = state.queues.get_mut(&sid)?;
        let job = queue.pop_front()?;
        if queue.is_empty() {
            state.queues.remove(&sid);
        } else {
            state.rr_order.push_back(sid);
        }
        *state.active_per_session.entry(sid).or_insert(0) += 1;
        Some(job)
    }

    fn worker_loop(shared: Arc<(Mutex<FairQueueState>, Condvar)>) {
        let (lock, cvar) = &*shared;
        loop {
            let job = {
                let Ok(mut state) = lock.lock() else {
                    return;
                };
                loop {
                    if let Some(job) = pop_fair_job(&mut state) {
                        break job;
                    }
                    if state.stopping {
                        state.spawned_workers = state.spawned_workers.saturating_sub(1);
                        return;
                    }
                    state.idle_workers += 1;
                    state = match cvar.wait(state) {
                        Ok(s) => {
                            let mut s = s;
                            s.idle_workers = s.idle_workers.saturating_sub(1);
                            s
                        }
                        Err(_) => return,
                    };
                }
            };

            let sid = job.session_id;
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                mcp::with_session_context(&job.context, || mcp::run(job.ready))
            }));
            let response = match outcome {
                Ok(resp) => resp,
                Err(_) => job.panicked,
            };
            if job
                .answered
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                job.inbox.push(sid, response);
            }
            job.session_in_flight.fetch_sub(1, Ordering::AcqRel);
            job.total_in_flight.fetch_sub(1, Ordering::AcqRel);
            // Wake the I/O loop even if the watchdog already answered, so an
            // EOF-draining session or idle daemon notices `in_flight` hit 0.
            job.inbox.wake.notify();

            if let Ok(mut state) = lock.lock() {
                if let Some(active) = state.active_per_session.get_mut(&sid) {
                    *active = active.saturating_sub(1);
                    if *active == 0 {
                        state.active_per_session.remove(&sid);
                    }
                }
            }
        }
    }

    /// Non-blocking bounded NDJSON line framer matching `ndjson::read_frame`.
    struct LineFramer {
        buf: Vec<u8>,
        discarding: bool,
    }

    enum FramedLine {
        Line(String),
        Oversized,
        InvalidUtf8,
    }

    impl LineFramer {
        fn new() -> Self {
            Self {
                buf: Vec::new(),
                discarding: false,
            }
        }

        fn push_bytes(&mut self, bytes: &[u8], out: &mut Vec<FramedLine>) {
            for &b in bytes {
                if self.discarding {
                    if b == b'\n' {
                        self.discarding = false;
                        out.push(FramedLine::Oversized);
                    }
                    continue;
                }
                if b == b'\n' {
                    let raw = std::mem::take(&mut self.buf);
                    match String::from_utf8(raw) {
                        Ok(mut s) => {
                            if s.ends_with('\r') {
                                s.pop();
                            }
                            out.push(FramedLine::Line(s));
                        }
                        Err(_) => out.push(FramedLine::InvalidUtf8),
                    }
                    continue;
                }
                // Count includes the eventual '\n'.
                if self.buf.len() + 1 >= MAX_FRAME_BYTES {
                    self.buf.clear();
                    self.discarding = true;
                } else {
                    self.buf.push(b);
                }
            }
        }

        fn finish_eof(&mut self, out: &mut Vec<FramedLine>) {
            if self.discarding {
                self.discarding = false;
                out.push(FramedLine::Oversized);
                return;
            }
            if !self.buf.is_empty() {
                let raw = std::mem::take(&mut self.buf);
                match String::from_utf8(raw) {
                    Ok(mut s) => {
                        if s.ends_with('\r') {
                            s.pop();
                        }
                        out.push(FramedLine::Line(s));
                    }
                    Err(_) => out.push(FramedLine::InvalidUtf8),
                }
            }
        }
    }

    struct ClientSession {
        id: SessionId,
        stream: UnixStream,
        connected_at: Instant,
        handshake_done: bool,
        context: SessionContext,
        era: Era,
        call_budget: Duration,
        write_timeout: Duration,
        response_cap: usize,
        framer: LineFramer,
        write_queue: VecDeque<Vec<u8>>,
        write_offset: usize,
        write_stalled_since: Option<Instant>,
        in_flight: Arc<AtomicUsize>,
        eof_received: bool,
        closed: bool,
    }

    impl ClientSession {
        fn new(id: SessionId, stream: UnixStream) -> Self {
            Self {
                id,
                stream,
                connected_at: Instant::now(),
                handshake_done: false,
                context: SessionContext::default(),
                era: Era::Unknown,
                call_budget: DEFAULT_CALL_BUDGET,
                write_timeout: DEFAULT_WRITE_TIMEOUT,
                response_cap: MAX_FRAME_BYTES,
                framer: LineFramer::new(),
                write_queue: VecDeque::new(),
                write_offset: 0,
                write_stalled_since: None,
                in_flight: Arc::new(AtomicUsize::new(0)),
                eof_received: false,
                closed: false,
            }
        }

        fn enqueue_raw(&mut self, bytes: Vec<u8>) {
            if self.closed {
                return;
            }
            let was_empty = self.write_queue.is_empty();
            self.write_queue.push_back(bytes);
            if was_empty {
                self.write_stalled_since = Some(Instant::now());
            }
        }

        fn enqueue_response(&mut self, response: &JsonRpcResponse) {
            if self.closed {
                return;
            }
            let line = match serde_json::to_string(response) {
                Ok(line) => line,
                Err(error) => {
                    log::error!(target: "mcp", "response could not be serialized: {error}");
                    serde_json::to_string(&mcp::err(
                        response.id.clone(),
                        -32603,
                        "response could not be serialized",
                        None,
                    ))
                    .unwrap_or_else(|_| {
                        r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32603,"message":"internal error"}}"#
                            .to_string()
                    })
                }
            };
            let size = line.len() + 1;
            let final_line = if size > self.response_cap {
                match refusal_line(&response.id, size, self.response_cap) {
                    Some(refusal) => refusal,
                    None => return,
                }
            } else {
                line
            };
            let mut bytes = final_line.into_bytes();
            bytes.push(b'\n');
            self.enqueue_raw(bytes);
        }

        fn flush_writes(&mut self) {
            while let Some(front) = self.write_queue.front() {
                match self.stream.write(&front[self.write_offset..]) {
                    Ok(0) => {
                        self.closed = true;
                        return;
                    }
                    Ok(n) => {
                        self.write_offset += n;
                        if self.write_offset >= front.len() {
                            self.write_queue.pop_front();
                            self.write_offset = 0;
                        }
                        if self.write_queue.is_empty() {
                            self.write_stalled_since = None;
                        } else {
                            self.write_stalled_since = Some(Instant::now());
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        if let Some(since) = self.write_stalled_since {
                            if since.elapsed() >= self.write_timeout {
                                log::warn!(
                                    target: "mcp",
                                    "shim session {} stalled past write timeout; dropping session",
                                    self.id
                                );
                                self.closed = true;
                            }
                        } else {
                            self.write_stalled_since = Some(Instant::now());
                        }
                        return;
                    }
                    Err(e) => {
                        log::warn!(target: "mcp", "shim write failed: {e}; closing session");
                        self.closed = true;
                        return;
                    }
                }
            }
        }
    }

    fn refusal_line(id: &Value, bytes: usize, cap: usize) -> Option<String> {
        let shown: String = id.to_string().chars().take(64).collect();
        log::warn!(
            target: "mcp",
            "response for request {shown} is {bytes} bytes, past the {cap} byte cap; answering with an error"
        );
        for answering in [id, &Value::Null] {
            let refusal = mcp::err(
                answering.clone(),
                -32603,
                format!("response is {bytes} bytes; the frame cap is {cap}"),
                Some(json!({ "bytes": bytes, "cap": cap })),
            );
            if let Ok(line) = serde_json::to_string(&refusal) {
                if line.len() < cap {
                    return Some(line);
                }
            }
        }
        None
    }

    fn unlink_if_same_socket(path: &Path, expected_dev: u64, expected_ino: u64) {
        if let Ok(meta) = std::fs::symlink_metadata(path) {
            if meta.dev() == expected_dev && meta.ino() == expected_ino {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    /// Runs the shared MCP daemon until idle exit or binary-upgrade drain.
    pub fn run_daemon(socket_override: Option<PathBuf>, idle_ms: Option<u64>) -> i32 {
        let socket_path = match socket_override {
            Some(path) => path,
            None => match default_socket_path() {
                Ok(path) => path,
                Err(reason) => {
                    log::error!(target: "mcp", "daemon socket path error: {reason}");
                    return 1;
                }
            },
        };
        let listener = match local_socket::bind_private(&socket_path, "mcp daemon socket") {
            Ok(l) => l,
            Err(reason) => {
                log::error!(target: "mcp", "daemon failed to bind socket: {reason}");
                return 1;
            }
        };
        let bound_id = std::fs::symlink_metadata(&socket_path)
            .ok()
            .map(|m| (m.dev(), m.ino()));
        let my_uid = unsafe { libc::geteuid() };

        // Pre-warm the default modern catalog once so it is shared across all sessions.
        let _ = mcp::tools_for_era(true);

        let inbox = match OutboundInbox::new() {
            Ok(inbox) => Arc::new(inbox),
            Err(err) => {
                log::error!(target: "mcp", "daemon wake pipe failed: {err}");
                if let Some((dev, ino)) = bound_id {
                    unlink_if_same_socket(&socket_path, dev, ino);
                }
                return 1;
            }
        };
        let watchlist = Arc::new(SharedWatchlist::default());
        spawn_shared_watchdog(Arc::clone(&watchlist), Arc::clone(&inbox));

        let pool = WorkerPool::new(daemon_worker_limit());
        let total_in_flight = Arc::new(AtomicUsize::new(0));
        let bin_identity = BinaryIdentity::current();
        let idle_timeout = daemon_idle_timeout(idle_ms);
        let idle_poll = idle_poll_interval();

        log::info!(
            target: "mcp",
            "shared MCP daemon listening at {} (pid {}, max_workers {})",
            socket_path.display(),
            std::process::id(),
            pool.max_workers
        );

        let mut listener_opt: Option<UnixListener> = Some(listener);
        let mut sessions: HashMap<SessionId, ClientSession> = HashMap::new();
        let mut next_session_id: SessionId = 1;
        let mut last_bin_check = Instant::now();
        let mut draining_since: Option<Instant> = None;
        let mut drain_max_budget = Duration::from_secs(1);
        let mut idle_since: Option<Instant> = Some(Instant::now());
        let mut orphan_workers_since: Option<Instant> = None;
        let mut scratch = [0u8; 8192];
        let wake_fd = inbox.wake.reader_fd();

        loop {
            // 1. Drain completed responses from workers and watchdog.
            for msg in inbox.drain_all() {
                if let Some(session) = sessions.get_mut(&msg.session_id) {
                    session.enqueue_response(&msg.response);
                    session.flush_writes();
                }
            }

            // 2. Check binary replacement periodically.
            if draining_since.is_none() && last_bin_check.elapsed() >= idle_poll {
                last_bin_check = Instant::now();
                if bin_identity
                    .as_ref()
                    .is_some_and(BinaryIdentity::changed_on_disk)
                {
                    log::info!(
                        target: "mcp",
                        "waylode-mcp binary changed on disk; stopping new accepts and draining"
                    );
                    listener_opt = None;
                    if let Some((dev, ino)) = bound_id {
                        unlink_if_same_socket(&socket_path, dev, ino);
                    }
                    drain_max_budget = sessions
                        .values()
                        .map(|s| s.call_budget)
                        .max()
                        .unwrap_or(Duration::from_secs(1));
                    draining_since = Some(Instant::now());
                }
            }

            // 3. Enforce handshake/write timeouts and clean up finished sessions.
            let now = Instant::now();
            let mut to_remove = Vec::new();
            for (&sid, session) in &mut sessions {
                if !session.handshake_done
                    && now.duration_since(session.connected_at) >= HANDSHAKE_TIMEOUT
                {
                    session.closed = true;
                }
                if let Some(since) = session.write_stalled_since {
                    if now.duration_since(since) >= session.write_timeout {
                        log::warn!(target: "mcp", "shim session {sid} write timed out; dropping");
                        session.closed = true;
                    }
                }
                let in_flight = session.in_flight.load(Ordering::Acquire);
                if session.closed
                    || (session.eof_received && in_flight == 0 && session.write_queue.is_empty())
                    || (draining_since.is_some()
                        && in_flight == 0
                        && session.write_queue.is_empty())
                {
                    to_remove.push(sid);
                }
            }
            for sid in to_remove {
                sessions.remove(&sid);
            }

            // 4. Check exit conditions (draining complete, idle timeout, or orphaned workers).
            let active_workers = total_in_flight.load(Ordering::Acquire);
            if let Some(since) = draining_since {
                if sessions.is_empty()
                    || (active_workers == 0 && sessions.values().all(|s| s.write_queue.is_empty()))
                    || since.elapsed() >= drain_max_budget + DRAIN_GRACE
                {
                    log::info!(target: "mcp", "daemon drain complete; exiting");
                    break;
                }
            } else if sessions.is_empty() {
                if active_workers == 0 {
                    orphan_workers_since = None;
                    let since = *idle_since.get_or_insert(now);
                    if now.duration_since(since) >= idle_timeout {
                        log::info!(target: "mcp", "daemon idle with zero shims; exiting");
                        break;
                    }
                } else {
                    // All shims disconnected, leaving only in-flight/abandoned
                    // workers. Give them a brief grace period to finish; if they
                    // remain stuck, exit so procguard::reap_all cleans up children.
                    let since = *orphan_workers_since.get_or_insert(now);
                    if now.duration_since(since) >= drain_max_budget + DRAIN_GRACE {
                        log::info!(
                            target: "mcp",
                            "all shims gone with stuck workers; retiring to reap children"
                        );
                        break;
                    }
                }
            } else {
                idle_since = None;
                orphan_workers_since = None;
                drain_max_budget = sessions
                    .values()
                    .map(|s| s.call_budget)
                    .max()
                    .unwrap_or(Duration::from_secs(1));
            }

            // 5. Build pollfd set: [wake_fd, optional listener_fd, session_fds...].
            let mut poll_fds: Vec<libc::pollfd> = Vec::with_capacity(sessions.len() + 2);
            poll_fds.push(libc::pollfd {
                fd: wake_fd,
                events: libc::POLLIN,
                revents: 0,
            });
            let listener_idx = if let Some(ref listener) = listener_opt {
                let idx = poll_fds.len();
                poll_fds.push(libc::pollfd {
                    fd: listener.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                });
                Some(idx)
            } else {
                None
            };
            let session_ids: Vec<SessionId> = sessions.keys().copied().collect();
            let session_start_idx = poll_fds.len();
            for &sid in &session_ids {
                let session = &sessions[&sid];
                let mut events = 0i16;
                if !session.eof_received && draining_since.is_none() {
                    events |= libc::POLLIN;
                }
                if !session.write_queue.is_empty() {
                    events |= libc::POLLOUT;
                }
                poll_fds.push(libc::pollfd {
                    fd: session.stream.as_raw_fd(),
                    events,
                    revents: 0,
                });
            }

            // Compute bounded poll timeout.
            let mut wait = idle_poll;
            if let Some(since) = idle_since {
                wait = wait.min(idle_timeout.saturating_sub(since.elapsed()));
            }
            if let Some(since) = draining_since {
                wait = wait.min((drain_max_budget + DRAIN_GRACE).saturating_sub(since.elapsed()));
            }
            if let Some(since) = orphan_workers_since {
                wait = wait.min((drain_max_budget + DRAIN_GRACE).saturating_sub(since.elapsed()));
            }
            for session in sessions.values() {
                if let Some(since) = session.write_stalled_since {
                    wait = wait.min(session.write_timeout.saturating_sub(since.elapsed()));
                }
            }
            let wait_ms = i32::try_from(wait.as_millis().max(1)).unwrap_or(i32::MAX);

            let ready = unsafe {
                libc::poll(
                    poll_fds.as_mut_ptr(),
                    poll_fds.len() as libc::nfds_t,
                    wait_ms,
                )
            };
            if ready < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                log::error!(target: "mcp", "daemon poll failed: {err}");
                break;
            }

            if poll_fds[0].revents & libc::POLLIN != 0 {
                inbox.wake.drain();
            }

            // 6. Accept new connections.
            if let Some(idx) = listener_idx {
                if poll_fds[idx].revents & libc::POLLIN != 0 {
                    if let Some(ref listener) = listener_opt {
                        loop {
                            match listener.accept() {
                                Ok((stream, _)) => {
                                    if local_socket::peer_uid(&stream) != Some(my_uid) {
                                        log::warn!(
                                            target: "mcp",
                                            "rejected connection from mismatched peer UID"
                                        );
                                        continue;
                                    }
                                    if stream.set_nonblocking(true).is_err() {
                                        continue;
                                    }
                                    let sid = next_session_id;
                                    next_session_id += 1;
                                    sessions.insert(sid, ClientSession::new(sid, stream));
                                    idle_since = None;
                                }
                                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                                Err(e) => {
                                    log::warn!(target: "mcp", "daemon accept error: {e}");
                                    break;
                                }
                            }
                        }
                    }
                }
            }

            // 7. Service readable/writable client sessions.
            for (offset, &sid) in session_ids.iter().enumerate() {
                let rev = poll_fds[session_start_idx + offset].revents;
                if rev == 0 {
                    continue;
                }
                let Some(session) = sessions.get_mut(&sid) else {
                    continue;
                };
                if rev & libc::POLLOUT != 0 {
                    session.flush_writes();
                }
                if rev & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0
                    && !session.closed
                    && !session.eof_received
                {
                    let mut frames = Vec::new();
                    loop {
                        match session.stream.read(&mut scratch) {
                            Ok(0) => {
                                session.eof_received = true;
                                session.framer.finish_eof(&mut frames);
                                break;
                            }
                            Ok(n) => {
                                session.framer.push_bytes(&scratch[..n], &mut frames);
                            }
                            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                            Err(_) => {
                                session.closed = true;
                                break;
                            }
                        }
                    }
                    for frame in frames {
                        if session.closed {
                            break;
                        }
                        handle_session_frame(
                            session,
                            frame,
                            &pool,
                            &watchlist,
                            &inbox,
                            &total_in_flight,
                        );
                    }
                    session.flush_writes();
                }
            }
        }

        // Cleanup before returning to `exit_reaping`.
        watchlist.stop();
        pool.shutdown();
        drop(listener_opt);
        if let Some((dev, ino)) = bound_id {
            unlink_if_same_socket(&socket_path, dev, ino);
        }
        0
    }

    fn handle_session_frame(
        session: &mut ClientSession,
        frame: FramedLine,
        pool: &WorkerPool,
        watchlist: &Arc<SharedWatchlist>,
        inbox: &Arc<OutboundInbox>,
        total_in_flight: &Arc<AtomicUsize>,
    ) {
        if !session.handshake_done {
            let FramedLine::Line(line) = frame else {
                session.closed = true;
                return;
            };
            let Ok(hello) = serde_json::from_str::<ShimHello>(&line) else {
                session.closed = true;
                return;
            };
            if hello.protocol != DAEMON_PROTOCOL_VERSION || hello.kind != "waylode_mcp_shim_hello" {
                session.closed = true;
                return;
            }
            session.context = hello.context;
            session.call_budget =
                Duration::from_millis(hello.call_budget_ms.max(1)).min(MAX_ENV_WINDOW);
            session.write_timeout =
                Duration::from_millis(hello.write_timeout_ms.max(1)).min(MAX_ENV_WINDOW);
            session.response_cap = hello.max_response_bytes.clamp(1, MAX_FRAME_BYTES);
            session.handshake_done = true;

            let ack = DaemonAck {
                kind: "waylode_mcp_daemon_ack".to_string(),
                protocol: DAEMON_PROTOCOL_VERSION,
                daemon_pid: std::process::id(),
            };
            if let Ok(mut ack_line) = serde_json::to_string(&ack) {
                ack_line.push('\n');
                session.enqueue_raw(ack_line.into_bytes());
            }
            return;
        }

        let line = match frame {
            FramedLine::Line(line) => line,
            FramedLine::Oversized => {
                let response = mcp::err(
                    Value::Null,
                    -32700,
                    format!("Parse error: message exceeds the {MAX_FRAME_BYTES}-byte frame cap"),
                    None,
                );
                session.enqueue_response(&response);
                return;
            }
            FramedLine::InvalidUtf8 => {
                let response = mcp::err(
                    Value::Null,
                    -32700,
                    "Parse error: frame is not valid UTF-8",
                    None,
                );
                session.enqueue_response(&response);
                return;
            }
        };

        if line.trim().is_empty() {
            return;
        }

        let request: JsonRpcRequest = match serde_json::from_str(&line) {
            Ok(req) => req,
            Err(_) => {
                if let Some(response) = malformed_jsonrpc(&line) {
                    session.enqueue_response(&response);
                }
                return;
            }
        };

        match mcp::accept(request, &mut session.era) {
            Accepted::Silent => {}
            Accepted::Answered(response) => {
                session.enqueue_response(&response);
            }
            Accepted::Ready(ready) => {
                if mcp::is_inline_method(ready.method()) {
                    let panicked = ready.panicked();
                    let response = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        mcp::with_session_context(&session.context, || mcp::run(ready))
                    }))
                    .unwrap_or(panicked);
                    session.enqueue_response(&response);
                    return;
                }

                let current = session.in_flight.load(Ordering::Acquire);
                if current >= MAX_IN_FLIGHT_PER_SESSION {
                    let response = mcp::err(
                        ready.id().clone(),
                        -32603,
                        format!(
                            "server has been at its {MAX_IN_FLIGHT_PER_SESSION} concurrent request ceiling; retry"
                        ),
                        Some(json!({
                            "method": ready.method(),
                            "maxInFlight": MAX_IN_FLIGHT_PER_SESSION
                        })),
                    );
                    session.enqueue_response(&response);
                    return;
                }
                session.in_flight.fetch_add(1, Ordering::AcqRel);
                total_in_flight.fetch_add(1, Ordering::AcqRel);

                let answered = Arc::new(AtomicBool::new(false));
                let budget = session.call_budget;
                let timeout_response = ready.timed_out(budget);
                let panicked = ready.panicked();
                let unstarted = ready.unstarted();

                if !watchlist.push(WatchPending {
                    session_id: session.id,
                    deadline: Instant::now() + budget,
                    answered: Arc::clone(&answered),
                    timeout_response,
                }) {
                    session.in_flight.fetch_sub(1, Ordering::AcqRel);
                    total_in_flight.fetch_sub(1, Ordering::AcqRel);
                    session.enqueue_response(&panicked);
                    return;
                }

                let job = WorkerJob {
                    session_id: session.id,
                    context: session.context.clone(),
                    ready,
                    panicked,
                    answered: Arc::clone(&answered),
                    session_in_flight: Arc::clone(&session.in_flight),
                    total_in_flight: Arc::clone(total_in_flight),
                    inbox: Arc::clone(inbox),
                };
                if let Err(err) = pool.submit(job) {
                    if answered
                        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok()
                    {
                        log::error!(target: "mcp", "worker pool submission failed: {err}");
                        session.enqueue_response(&unstarted);
                    }
                    session.in_flight.fetch_sub(1, Ordering::AcqRel);
                    total_in_flight.fetch_sub(1, Ordering::AcqRel);
                }
            }
        }
    }
}
