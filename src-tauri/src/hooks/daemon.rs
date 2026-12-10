//! Persistent local-socket hook daemon and thin-client RPC transport (Unix).
//!
//! Every `waylode-hook` invocation previously paid full process initialization
//! (durable log file locking, `procguard-shutdown` signal pipe/thread, and
//! `BoundedOutput` writer threads). This module routes eligible hook
//! subcommands through a thin client over a private Unix domain socket to a
//! persistent `waylode-hook daemon` process that initializes logging and signal
//! handling once, serves concurrent requests on a bounded worker pool with
//! per-request caller isolation, and exits cleanly after an idle timeout.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::io::{AsRawFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::deadline::DeadlineStream;
use crate::hooks::{
    self, advisory_once, deliver, permission_bridge, CallerContext, HookError, MAX_INPUT_BYTES,
    TOTAL_BUDGET,
};
use crate::local_socket::{self, Wake};

/// Wire protocol version. Bumped on any incompatible frame change.
pub const PROTOCOL_VERSION: u32 = 1;

/// Default socket filename inside `tool_config::default_config_dir()`.
pub const SOCKET_FILE: &str = "hook-daemon.sock";

/// Environment variable overriding the hook daemon socket path (primarily for
/// tests and isolated profiles).
pub const SOCKET_ENV: &str = "WAYLODE_HOOK_DAEMON_SOCKET";

/// When truthy (`1`/`true`/`yes`/`on`), disables the thin-client daemon path
/// and forces local one-shot execution.
pub const NO_DAEMON_ENV: &str = "WAYLODE_HOOK_NO_DAEMON";

/// When truthy, prevents the thin client from auto-spawning a background
/// daemon when the socket is absent (it still connects if one is already
/// running).
pub const NO_SPAWN_ENV: &str = "WAYLODE_HOOK_DAEMON_NO_SPAWN";

/// Default idle shutdown timeout for the persistent daemon.
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(300);

/// Default bounded worker pool size inside the daemon.
pub const DEFAULT_MAX_WORKERS: usize = 16;

/// Subcommands eligible for thin-client routing to the persistent daemon.
/// Special-contract modes (`lease`, `--version`, `--help`, `term`, `daemon`,
/// `worktree-create`, `worktree-remove`) always execute locally.
pub const ELIGIBLE_SUBCOMMANDS: &[&str] = &[
    "collision-guard",
    "command-gate",
    "session-brief",
    "notify",
    "deliver",
    "peer-inbox",
    "stop-or-notify",
    "permission-bridge",
];

/// Maximum size of a `ServerHello` JSON frame.
const MAX_HELLO_BYTES: usize = 8 * 1024;
/// Maximum size of a `RequestMeta` JSON frame (excluding raw stdin payload).
const MAX_META_BYTES: usize = 64 * 1024;
/// Maximum size of a `HookResponse` JSON frame.
const MAX_RESPONSE_BYTES: usize = MAX_INPUT_BYTES + 64 * 1024;
/// Upper bound for waiting on the server's initial hello frame.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_millis(500);
/// Upper bound for writing a quick `Busy` or `Rejected` reply.
const QUICK_REPLY_TIMEOUT: Duration = Duration::from_millis(250);
/// Grace margin added to long-waiting subcommands (`deliver`, `permission-bridge`)
/// on the client socket deadline so the daemon finishes and replies cleanly.
const LONG_WAIT_MARGIN: Duration = Duration::from_secs(5);

/// Whether `subcommand` is eligible for thin-client daemon routing.
pub fn is_eligible_subcommand(subcommand: &str) -> bool {
    ELIGIBLE_SUBCOMMANDS.contains(&subcommand)
}

/// Resolves the hook daemon socket path: `WAYLODE_HOOK_DAEMON_SOCKET` if set
/// and non-empty, otherwise `<default_config_dir>/hook-daemon.sock`.
pub fn default_socket_path() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os(SOCKET_ENV) {
        if !explicit.is_empty() {
            return Some(PathBuf::from(explicit));
        }
    }
    Some(crate::tool_config::default_config_dir()?.join(SOCKET_FILE))
}

fn env_is_truthy(key: &str) -> bool {
    std::env::var(key).ok().is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

/// Returns `true` when the daemon thin-client path is disabled by environment.
pub fn daemon_disabled() -> bool {
    env_is_truthy(NO_DAEMON_ENV)
}

/* ── Wire protocol types ──────────────────────────────────────────────────── */

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ServerHello {
    v: u32,
    identity: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum RequestMeta {
    Execute {
        subcommand: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        argument: Option<String>,
        #[serde(default)]
        flag_is_agy: bool,
        context: CallerContext,
    },
    Shutdown,
}

/// Result returned by the hook daemon for one invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HookResponse {
    Completed {
        exit_code: i32,
        #[serde(default)]
        stdout: String,
        #[serde(default)]
        stderr: String,
    },
    Busy,
    Rejected {
        reason: String,
    },
}

fn write_json_frame<W: Write, T: Serialize>(
    writer: &mut W,
    value: &T,
    max_len: usize,
) -> io::Result<()> {
    let bytes = serde_json::to_vec(value)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    if bytes.is_empty() || bytes.len() > max_len {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("frame length {} exceeds bound {max_len}", bytes.len()),
        ));
    }
    let len = u32::try_from(bytes.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "frame too large"))?;
    writer.write_all(&len.to_be_bytes())?;
    writer.write_all(&bytes)?;
    writer.flush()
}

fn read_json_frame<R: Read, T: for<'de> Deserialize<'de>>(
    reader: &mut R,
    max_len: usize,
) -> io::Result<T> {
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf)?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > max_len {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame length {len} outside 1..={max_len}"),
        ));
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload)?;
    serde_json::from_slice(&payload)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("malformed frame: {e}")))
}

fn write_bytes_frame<W: Write>(writer: &mut W, bytes: &[u8], max_len: usize) -> io::Result<()> {
    if bytes.len() > max_len {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("payload length {} exceeds bound {max_len}", bytes.len()),
        ));
    }
    let len = u32::try_from(bytes.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "payload too large"))?;
    writer.write_all(&len.to_be_bytes())?;
    if !bytes.is_empty() {
        writer.write_all(bytes)?;
    }
    writer.flush()
}

fn read_bytes_frame<R: Read>(reader: &mut R, max_len: usize) -> io::Result<Vec<u8>> {
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf)?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > max_len {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("payload length {len} exceeds bound {max_len}"),
        ));
    }
    let mut payload = vec![0u8; len];
    if len > 0 {
        reader.read_exact(&mut payload)?;
    }
    Ok(payload)
}

/* ── Non-spawning bounded I/O for thin client ─────────────────────────────── */

/// Writes `data` to `fd` (e.g. `STDOUT_FILENO` / `STDERR_FILENO`) using `poll`
/// + `write` with a wall-clock `timeout` and zero background thread spawns.
pub fn write_fd_bounded(fd: RawFd, data: &[u8], timeout: Duration) -> io::Result<()> {
    if data.is_empty() {
        return Ok(());
    }
    let deadline = Instant::now() + timeout;
    let mut written = 0usize;
    while written < data.len() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "bounded fd write timed out",
            ));
        }
        let millis = i32::try_from(remaining.as_millis().max(1)).unwrap_or(i32::MAX);
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLOUT,
            revents: 0,
        };
        // SAFETY: one initialised `pollfd` describing `fd` for the duration of the call.
        let rc = unsafe { libc::poll(&mut pfd, 1, millis) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if rc == 0 {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "bounded fd write timed out",
            ));
        }
        if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0
            && pfd.revents & libc::POLLOUT == 0
        {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "output descriptor closed",
            ));
        }
        let chunk = &data[written..];
        // SAFETY: `chunk` is a valid slice for the duration of the call.
        let n = unsafe { libc::write(fd, chunk.as_ptr().cast(), chunk.len()) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "wrote zero bytes to output descriptor",
            ));
        }
        written += n as usize;
    }
    Ok(())
}

/// Reads up to `max_bytes` from `fd` before `deadline` without spawning a
/// worker thread. Returns `Err(InvalidData)` if input exceeds `max_bytes`, or
/// `Err(TimedOut)` if `deadline` expires before EOF.
fn read_fd_bounded(fd: RawFd, max_bytes: usize, deadline: Instant) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "stdin read timed out",
            ));
        }
        let millis = i32::try_from(remaining.as_millis().max(1)).unwrap_or(i32::MAX);
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one initialised `pollfd` describing `fd` for the duration of the call.
        let rc = unsafe { libc::poll(&mut pfd, 1, millis) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if rc == 0 {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "stdin read timed out",
            ));
        }
        // SAFETY: `buf` is a live stack buffer for the duration of the call.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if n == 0 {
            return Ok(out);
        }
        let n = n as usize;
        if out.len() + n > max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("hook stdin exceeded its {} byte limit", max_bytes),
            ));
        }
        out.extend_from_slice(&buf[..n]);
    }
}

/* ── Thin client ──────────────────────────────────────────────────────────── */

/// Outcome of attempting to route one hook call through the local daemon.
#[derive(Debug)]
pub enum ClientOutcome {
    /// Daemon handled the request; write `stdout`/`stderr` and exit with `exit_code`.
    Handled {
        exit_code: i32,
        stdout: String,
        stderr: String,
    },
    /// Daemon was absent, stale, busy, or closed before answering; execute
    /// locally (reusing `cached_stdin` if stdin was already read).
    FallbackLocal {
        cached_stdin: Option<Vec<u8>>,
        spawn_daemon: bool,
    },
    /// The caller's `TOTAL_BUDGET` expired while waiting on the daemon; fail
    /// open (exit 0, `{}` on Antigravity) without blocking the tool call.
    TimedOut,
}

/// Computes the wall-clock deadline for a thin-client exchange. Long-waiting
/// subcommands (`deliver`, `permission-bridge`) use their configured wait
/// ceiling plus margin; all other subcommands are strictly bounded by the
/// caller's remaining [`TOTAL_BUDGET`].
fn client_exchange_budget(subcommand: &str, ctx: &CallerContext) -> Duration {
    match subcommand {
        "deliver" => {
            let wait = deliver::wait_limit(
                ctx.env_compat(deliver::WAIT_ENV, deliver::LEGACY_WAIT_ENV)
                    .as_deref(),
            );
            wait.saturating_add(LONG_WAIT_MARGIN)
        }
        "permission-bridge" => {
            let wait = permission_bridge::wait_limit(
                ctx.env_compat(
                    permission_bridge::WAIT_ENV,
                    permission_bridge::LEGACY_WAIT_ENV,
                )
                .as_deref(),
            );
            wait.saturating_add(LONG_WAIT_MARGIN)
        }
        _ => hooks::remaining_total_budget().unwrap_or(TOTAL_BUDGET),
    }
}

/// Whether the thin client needs to read stdin before sending `Execute`.
fn subcommand_wants_stdin(subcommand: &str, argument: Option<&str>, ctx: &CallerContext) -> bool {
    if subcommand != "notify" {
        return true;
    }
    match argument.and_then(crate::alerts::bridge::event) {
        None => false,
        Some(event) => {
            event.role == crate::alerts::bridge::Role::Banner
                || ctx
                    .env_compat(
                        crate::alerts::bridge::SESSION_ENV,
                        crate::alerts::bridge::LEGACY_SESSION_ENV,
                    )
                    .is_some_and(|s| crate::alerts::bridge::valid_key(&s))
        }
    }
}

/// Attempts to route one eligible hook invocation to the persistent daemon on
/// `default_socket_path()`. Performs zero log locking, zero signal-thread
/// creation, and zero `BoundedOutput` thread spawns.
pub fn try_remote_default(
    subcommand: &str,
    argument: Option<&str>,
    flag_is_agy: bool,
) -> ClientOutcome {
    if daemon_disabled() || !is_eligible_subcommand(subcommand) {
        return ClientOutcome::FallbackLocal {
            cached_stdin: None,
            spawn_daemon: false,
        };
    }
    let Some(socket_path) = default_socket_path() else {
        return ClientOutcome::FallbackLocal {
            cached_stdin: None,
            spawn_daemon: false,
        };
    };
    let context = CallerContext::capture_current();
    try_remote_at(
        &socket_path,
        subcommand,
        argument,
        flag_is_agy,
        context,
        io::stdin().as_raw_fd(),
        None,
    )
}

/// Connects to `socket_path` and sends one framed hook request.
/// `preloaded_stdin`, when `Some`, bypasses reading `stdin_fd` (used by tests).
#[allow(clippy::too_many_arguments)]
pub fn try_remote_at(
    socket_path: &Path,
    subcommand: &str,
    argument: Option<&str>,
    flag_is_agy: bool,
    mut context: CallerContext,
    stdin_fd: RawFd,
    preloaded_stdin: Option<Vec<u8>>,
) -> ClientOutcome {
    let total_budget = client_exchange_budget(subcommand, &context);
    if total_budget.is_zero() {
        return ClientOutcome::TimedOut;
    }
    let deadline = Instant::now() + total_budget;

    let stream = match UnixStream::connect(socket_path) {
        Ok(stream) => stream,
        Err(_) => {
            return ClientOutcome::FallbackLocal {
                cached_stdin: preloaded_stdin,
                spawn_daemon: true,
            };
        }
    };

    // Verify the peer is our own UID before sending any caller environment or
    // hook payload over the socket.
    if !peer_uid_matches(local_socket::peer_uid(&stream), current_euid()) {
        return ClientOutcome::FallbackLocal {
            cached_stdin: preloaded_stdin,
            spawn_daemon: false,
        };
    }

    let handshake_deadline = deadline.min(Instant::now() + HANDSHAKE_TIMEOUT);
    let mut handshake_stream = DeadlineStream::new(stream, handshake_deadline);
    if handshake_stream.arm().is_err() {
        return ClientOutcome::FallbackLocal {
            cached_stdin: preloaded_stdin,
            spawn_daemon: false,
        };
    }

    let hello: ServerHello = match read_json_frame(&mut handshake_stream, MAX_HELLO_BYTES) {
        Ok(hello) => hello,
        Err(err) if err.kind() == io::ErrorKind::TimedOut => {
            return if Instant::now() >= deadline {
                ClientOutcome::TimedOut
            } else {
                ClientOutcome::FallbackLocal {
                    cached_stdin: preloaded_stdin,
                    spawn_daemon: false,
                }
            };
        }
        Err(_) => {
            return ClientOutcome::FallbackLocal {
                cached_stdin: preloaded_stdin,
                spawn_daemon: true,
            };
        }
    };

    let expected_identity = hooks::identity();
    if hello.v != PROTOCOL_VERSION || hello.identity != expected_identity {
        // Ask a compatible-protocol stale daemon to shut down cleanly so our
        // replacement daemon can bind the socket.
        if hello.v == PROTOCOL_VERSION {
            let _ = write_json_frame(
                &mut handshake_stream,
                &RequestMeta::Shutdown,
                MAX_META_BYTES,
            );
        }
        return ClientOutcome::FallbackLocal {
            cached_stdin: preloaded_stdin,
            spawn_daemon: true,
        };
    }

    // Now read stdin (if needed) bounded by our deadline.
    let stdin_bytes = if let Some(bytes) = preloaded_stdin {
        if bytes.len() > MAX_INPUT_BYTES {
            return ClientOutcome::FallbackLocal {
                cached_stdin: None,
                spawn_daemon: false,
            };
        }
        bytes
    } else if subcommand_wants_stdin(subcommand, argument, &context) {
        match read_fd_bounded(stdin_fd, MAX_INPUT_BYTES, deadline) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::TimedOut => {
                return ClientOutcome::TimedOut;
            }
            Err(_) => {
                // Stdin exceeded MAX_INPUT_BYTES or errored; fail open cleanly
                // matching waylode-hook's read_for error contract.
                return ClientOutcome::Handled {
                    exit_code: 0,
                    stdout: if flag_is_agy || hooks::is_antigravity_env() {
                        "{}\n".to_string()
                    } else {
                        String::new()
                    },
                    stderr: String::new(),
                };
            }
        }
    } else {
        Vec::new()
    };

    // Refresh remaining_budget_ms after handshake + stdin read.
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return ClientOutcome::TimedOut;
    }
    if !matches!(subcommand, "deliver" | "permission-bridge") {
        context.remaining_budget_ms = Some(
            u64::try_from(remaining.as_millis())
                .unwrap_or(u64::MAX)
                .min(u64::try_from(TOTAL_BUDGET.as_millis()).unwrap_or(u64::MAX)),
        );
    }

    let raw_stream = match handshake_stream.get_ref().try_clone() {
        Ok(s) => s,
        Err(_) => {
            return ClientOutcome::FallbackLocal {
                cached_stdin: Some(stdin_bytes),
                spawn_daemon: false,
            };
        }
    };
    drop(handshake_stream);

    let mut rpc_stream = DeadlineStream::new(raw_stream, deadline);
    if rpc_stream.arm().is_err() {
        return ClientOutcome::FallbackLocal {
            cached_stdin: Some(stdin_bytes),
            spawn_daemon: false,
        };
    }

    let meta = RequestMeta::Execute {
        subcommand: subcommand.to_string(),
        argument: argument.map(str::to_owned),
        flag_is_agy,
        context,
    };

    if write_json_frame(&mut rpc_stream, &meta, MAX_META_BYTES).is_err()
        || write_bytes_frame(&mut rpc_stream, &stdin_bytes, MAX_INPUT_BYTES).is_err()
    {
        return if Instant::now() >= deadline {
            ClientOutcome::TimedOut
        } else {
            ClientOutcome::FallbackLocal {
                cached_stdin: Some(stdin_bytes),
                spawn_daemon: false,
            }
        };
    }

    match read_json_frame::<_, HookResponse>(&mut rpc_stream, MAX_RESPONSE_BYTES) {
        Ok(HookResponse::Completed {
            exit_code,
            stdout,
            stderr,
        }) => ClientOutcome::Handled {
            exit_code,
            stdout,
            stderr,
        },
        Ok(HookResponse::Busy | HookResponse::Rejected { .. }) => {
            if Instant::now() >= deadline {
                ClientOutcome::TimedOut
            } else {
                ClientOutcome::FallbackLocal {
                    cached_stdin: Some(stdin_bytes),
                    spawn_daemon: false,
                }
            }
        }
        Err(err) if err.kind() == io::ErrorKind::TimedOut => ClientOutcome::TimedOut,
        Err(_) => {
            if Instant::now() >= deadline {
                ClientOutcome::TimedOut
            } else {
                ClientOutcome::FallbackLocal {
                    cached_stdin: Some(stdin_bytes),
                    spawn_daemon: false,
                }
            }
        }
    }
}

/// Spawns a detached `waylode-hook daemon` process in the background with
/// stdio redirected to `/dev/null` and its own session (`setsid`), so it
/// outlives the thin client without holding the host's stdout/stderr pipes open.
pub fn maybe_spawn_detached_daemon() {
    if daemon_disabled() || env_is_truthy(NO_SPAWN_ENV) {
        return;
    }
    let Some(socket_path) = default_socket_path() else {
        return;
    };
    spawn_detached_daemon_at(&socket_path);
}

/// Spawns a detached `waylode-hook daemon --socket <socket_path>` process.
pub fn spawn_detached_daemon_at(socket_path: &Path) {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("daemon")
        .arg("--socket")
        .arg(socket_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: `setsid()` is async-signal-safe and detaches the child into its
    // own session so the host's process-group signals and `procguard::reap_all`
    // in the thin client do not kill the newly spawned daemon.
    unsafe {
        cmd.pre_exec(|| {
            let _ = libc::setsid();
            Ok(())
        });
    }
    let _ = crate::procguard::LockedSpawn::spawn_locked(&mut cmd);
}

/* ── Persistent hook daemon ───────────────────────────────────────────────── */

/// Configuration for running a persistent hook daemon.
#[derive(Debug, Clone)]
pub struct DaemonConfig {
    pub socket_path: PathBuf,
    pub idle_timeout: Duration,
    pub max_workers: usize,
    /// Identity string advertised in `ServerHello`. Defaults to `hooks::identity()`.
    pub identity: String,
    /// Whether to invoke `procguard::reap_all(CHILD_GRACE)` before returning.
    /// Always `true` in production (`run_cli`); tests running in-process may
    /// set this to `false` because `reap_all` permanently closes `procguard::spawn`.
    pub reap_on_exit: bool,
    /// Expected peer UID. Defaults to `geteuid()`; configurable in tests to
    /// verify mismatched-UID rejection.
    pub expected_uid: u32,
}

impl DaemonConfig {
    pub fn new(socket_path: PathBuf) -> Self {
        Self {
            socket_path,
            idle_timeout: DEFAULT_IDLE_TIMEOUT,
            max_workers: DEFAULT_MAX_WORKERS,
            identity: hooks::identity(),
            reap_on_exit: true,
            expected_uid: current_euid(),
        }
    }
}

/// Reason the daemon exited its accept loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonExit {
    /// Another live daemon already holds the lock file.
    AlreadyRunning,
    /// No requests were in flight and the idle timeout elapsed.
    IdleTimeout,
    /// A `Shutdown` frame was received or a stop handle triggered shutdown.
    ShutdownRequested,
    /// The accept loop encountered an unrecoverable listener error.
    ListenerClosed,
}

/// Handle to trigger graceful shutdown of a running in-process daemon (used by
/// tests and signal integration).
#[derive(Clone)]
pub struct DaemonHandle {
    shutdown: Arc<AtomicBool>,
    wake: Arc<Wake>,
}

impl DaemonHandle {
    pub fn request_shutdown(&self) {
        self.shutdown.store(true, Ordering::Release);
        self.wake.notify();
    }
}

struct WorkQueue {
    items: VecDeque<UnixStream>,
    closed: bool,
}

struct SharedState {
    queue: Mutex<WorkQueue>,
    cv: Condvar,
    max_queued: usize,
    in_flight: AtomicUsize,
    last_activity_ms: AtomicU64,
    epoch: Instant,
    shutdown: Arc<AtomicBool>,
    wake: Arc<Wake>,
    identity: String,
}

impl SharedState {
    fn touch_activity(&self) {
        let elapsed = u64::try_from(self.epoch.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.last_activity_ms.store(elapsed, Ordering::Release);
    }

    fn idle_elapsed(&self) -> Duration {
        let now_ms = u64::try_from(self.epoch.elapsed().as_millis()).unwrap_or(u64::MAX);
        let last_ms = self.last_activity_ms.load(Ordering::Acquire);
        Duration::from_millis(now_ms.saturating_sub(last_ms))
    }
}

fn current_euid() -> u32 {
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// Returns `true` only when `peer` is `Some(uid)` matching `expected`.
pub(crate) fn peer_uid_matches(peer: Option<u32>, expected: u32) -> bool {
    peer == Some(expected)
}

fn lock_path_for(socket_path: &Path) -> PathBuf {
    let mut os = socket_path.as_os_str().to_os_string();
    os.push(".lock");
    PathBuf::from(os)
}

/// Acquires a non-blocking exclusive `flock` on the daemon lock file so
/// concurrent spawns never race to unlink/bind the same socket.
fn try_acquire_lock(socket_path: &Path) -> Result<Option<File>, String> {
    let lock_path = lock_path_for(socket_path);
    if let Some(dir) = lock_path.parent() {
        local_socket::private_dir(dir)?;
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(&lock_path)
        .map_err(|e| format!("{}: {e}", lock_path.display()))?;
    // SAFETY: `file` is a valid open descriptor owned by this scope.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::WouldBlock || err.raw_os_error() == Some(libc::EWOULDBLOCK)
        {
            return Ok(None);
        }
        return Err(format!("flock {}: {err}", lock_path.display()));
    }
    Ok(Some(file))
}

/// Runs the `waylode-hook daemon [--socket <path>] [--idle-secs <n>] [--idle-ms <n>]`
/// CLI mode. Initializes lazy logging and `procguard` signal handlers once,
/// runs the daemon until idle/shutdown, and returns the process exit code.
pub fn run_cli(args: &[String]) -> i32 {
    let mut socket_path: Option<PathBuf> = None;
    let mut idle_timeout = DEFAULT_IDLE_TIMEOUT;
    let mut max_workers = DEFAULT_MAX_WORKERS;

    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--socket" => {
                let Some(val) = iter.next() else {
                    eprintln!("waylode-hook daemon: --socket requires a path");
                    return 2;
                };
                socket_path = Some(PathBuf::from(val));
            }
            "--idle-secs" => {
                let Some(val) = iter.next().and_then(|v| v.parse::<u64>().ok()) else {
                    eprintln!("waylode-hook daemon: --idle-secs requires an integer");
                    return 2;
                };
                idle_timeout = Duration::from_secs(val.max(1));
            }
            "--idle-ms" => {
                let Some(val) = iter.next().and_then(|v| v.parse::<u64>().ok()) else {
                    eprintln!("waylode-hook daemon: --idle-ms requires an integer");
                    return 2;
                };
                idle_timeout = Duration::from_millis(val.max(10));
            }
            "--workers" => {
                let Some(val) = iter.next().and_then(|v| v.parse::<usize>().ok()) else {
                    eprintln!("waylode-hook daemon: --workers requires a positive integer");
                    return 2;
                };
                max_workers = val.clamp(1, 64);
            }
            "--help" | "-h" => {
                println!(
                    "Usage: waylode-hook daemon [--socket <path>] [--idle-secs <n>] [--idle-ms <n>] [--workers <n>]"
                );
                return 0;
            }
            other => {
                eprintln!("waylode-hook daemon: unknown option {other:?}");
                return 2;
            }
        }
    }

    let Some(socket_path) = socket_path.or_else(default_socket_path) else {
        eprintln!("waylode-hook daemon: could not resolve socket path");
        return 1;
    };

    crate::logging::init_for_headless_tick();
    crate::logging::install_panic_hook();
    let _ = crate::procguard::install_signal_handlers();

    let mut config = DaemonConfig::new(socket_path);
    config.idle_timeout = idle_timeout;
    config.max_workers = max_workers;
    config.reap_on_exit = true;

    match run_daemon(config, None) {
        Ok(_) => 0,
        Err(err) => {
            log::warn!(target: "hook-daemon", "hook daemon exited with error: {err}");
            1
        }
    }
}

/// Starts and runs the hook daemon synchronously on the current thread until
/// idle timeout, shutdown request, or listener failure. If `ready_tx` is
/// supplied, sends a [`DaemonHandle`] once the socket is bound and listening.
pub fn run_daemon(
    config: DaemonConfig,
    ready_tx: Option<std::sync::mpsc::Sender<DaemonHandle>>,
) -> Result<DaemonExit, String> {
    let _lock = match try_acquire_lock(&config.socket_path)? {
        Some(file) => file,
        None => return Ok(DaemonExit::AlreadyRunning),
    };

    let listener = local_socket::bind_private(&config.socket_path, "hook daemon socket")?;
    let bound_ino = std::fs::symlink_metadata(&config.socket_path)
        .ok()
        .map(|m| m.ino());

    let wake = Arc::new(Wake::new().map_err(|e| format!("wake pipe: {e}"))?);
    let shutdown = Arc::new(AtomicBool::new(false));
    let handle = DaemonHandle {
        shutdown: shutdown.clone(),
        wake: wake.clone(),
    };

    let worker_count = config.max_workers.max(1);
    let shared = Arc::new(SharedState {
        queue: Mutex::new(WorkQueue {
            items: VecDeque::new(),
            closed: false,
        }),
        cv: Condvar::new(),
        max_queued: worker_count.saturating_mul(2),
        in_flight: AtomicUsize::new(0),
        last_activity_ms: AtomicU64::new(0),
        epoch: Instant::now(),
        shutdown: shutdown.clone(),
        wake: wake.clone(),
        identity: config.identity.clone(),
    });

    let mut workers = Vec::with_capacity(worker_count);
    for idx in 0..worker_count {
        let state = shared.clone();
        let builder = std::thread::Builder::new().name(format!("waylode-hook-worker-{idx}"));
        let thread = builder
            .spawn(move || worker_loop(state))
            .map_err(|e| format!("failed to spawn hook daemon worker {idx}: {e}"))?;
        workers.push(thread);
    }

    if let Some(tx) = ready_tx {
        let _ = tx.send(handle);
    }

    let exit_reason = accept_loop(&listener, &shared, config.idle_timeout, config.expected_uid);

    // Signal workers to exit and wait for in-flight requests to finish.
    {
        let mut q = shared
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        q.closed = true;
        shared.cv.notify_all();
    }
    for worker in workers {
        let _ = worker.join();
    }

    // Remove the socket only if it is still the exact inode we bound.
    drop(listener);
    if let Some(expected_ino) = bound_ino {
        if let Ok(meta) = std::fs::symlink_metadata(&config.socket_path) {
            if meta.ino() == expected_ino {
                let _ = std::fs::remove_file(&config.socket_path);
            }
        }
    }

    crate::harness::sidecar::shutdown_for_hook_exit();
    if config.reap_on_exit {
        let sweep = crate::procguard::reap_all(crate::procguard::CHILD_GRACE);
        if !sweep.is_complete() {
            log::warn!(target: "hook-daemon", "{}", sweep.describe());
        }
    }

    Ok(exit_reason)
}

fn accept_loop(
    listener: &UnixListener,
    shared: &Arc<SharedState>,
    idle_timeout: Duration,
    expected_uid: u32,
) -> DaemonExit {
    let listener_fd = listener.as_raw_fd();
    let wake_fd = shared.wake.reader_fd();

    loop {
        if shared.shutdown.load(Ordering::Acquire) {
            return DaemonExit::ShutdownRequested;
        }

        let in_flight = shared.in_flight.load(Ordering::Acquire);
        let wait_timeout = if in_flight == 0 {
            let idle = shared.idle_elapsed();
            if idle >= idle_timeout {
                return DaemonExit::IdleTimeout;
            }
            Some(idle_timeout.saturating_sub(idle))
        } else {
            // While work is in flight, wake pipe notifies us on completion;
            // cap poll wait as a safety backstop.
            Some(Duration::from_secs(1))
        };

        let ready = local_socket::wait_readable_or_woken_within(listener_fd, wake_fd, wait_timeout);
        if ready.woken {
            shared.wake.drain();
        }
        if shared.shutdown.load(Ordering::Acquire) {
            return DaemonExit::ShutdownRequested;
        }
        if !ready.listener {
            continue;
        }

        loop {
            match listener.accept() {
                Ok((stream, _addr)) => {
                    let _ = stream.set_nonblocking(false);
                    if !peer_uid_matches(local_socket::peer_uid(&stream), expected_uid) {
                        log::warn!(
                            target: "hook-daemon",
                            "rejected hook daemon connection with mismatched peer UID"
                        );
                        drop(stream);
                        continue;
                    }
                    shared.touch_activity();
                    let mut q = shared
                        .queue
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if q.closed || q.items.len() >= shared.max_queued {
                        drop(q);
                        reply_busy(stream, &shared.identity);
                        continue;
                    }
                    q.items.push_back(stream);
                    shared.in_flight.fetch_add(1, Ordering::AcqRel);
                    shared.cv.notify_one();
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => {
                    log::warn!(target: "hook-daemon", "accept failed: {err}");
                    return DaemonExit::ListenerClosed;
                }
            }
        }
    }
}

fn reply_busy(stream: UnixStream, identity: &str) {
    let deadline = Instant::now() + QUICK_REPLY_TIMEOUT;
    let mut ds = DeadlineStream::new(stream, deadline);
    if ds.arm().is_ok() {
        let hello = ServerHello {
            v: PROTOCOL_VERSION,
            identity: identity.to_string(),
        };
        if write_json_frame(&mut ds, &hello, MAX_HELLO_BYTES).is_ok() {
            let _ = write_json_frame(&mut ds, &HookResponse::Busy, MAX_RESPONSE_BYTES);
        }
    }
}

fn worker_loop(shared: Arc<SharedState>) {
    loop {
        let stream = {
            let mut q = shared
                .queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            while q.items.is_empty() && !q.closed {
                q = shared
                    .cv
                    .wait(q)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            match q.items.pop_front() {
                Some(stream) => stream,
                None => return,
            }
        };

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            handle_connection(stream, &shared);
        }));
        if result.is_err() {
            log::error!(
                target: "hook-daemon",
                "hook daemon worker caught panic while handling connection"
            );
        }

        shared.touch_activity();
        if shared.in_flight.fetch_sub(1, Ordering::AcqRel) == 1 {
            shared.wake.notify();
        }
    }
}

fn handle_connection(stream: UnixStream, shared: &SharedState) {
    let initial_deadline = Instant::now() + TOTAL_BUDGET;
    let mut ds = DeadlineStream::new(stream, initial_deadline);
    if ds.arm().is_err() {
        return;
    }

    let hello = ServerHello {
        v: PROTOCOL_VERSION,
        identity: shared.identity.clone(),
    };
    if write_json_frame(&mut ds, &hello, MAX_HELLO_BYTES).is_err() {
        return;
    }

    let meta: RequestMeta = match read_json_frame(&mut ds, MAX_META_BYTES) {
        Ok(meta) => meta,
        Err(err) => {
            let _ = write_json_frame(
                &mut ds,
                &HookResponse::Rejected {
                    reason: format!("invalid request header: {err}"),
                },
                MAX_RESPONSE_BYTES,
            );
            return;
        }
    };

    match meta {
        RequestMeta::Shutdown => {
            shared.shutdown.store(true, Ordering::Release);
            shared.wake.notify();
        }
        RequestMeta::Execute {
            subcommand,
            argument,
            flag_is_agy,
            context,
        } => {
            if !is_eligible_subcommand(&subcommand) {
                let _ = write_json_frame(
                    &mut ds,
                    &HookResponse::Rejected {
                        reason: format!("subcommand {subcommand:?} is not eligible for daemon"),
                    },
                    MAX_RESPONSE_BYTES,
                );
                return;
            }

            let stdin_bytes = match read_bytes_frame(&mut ds, MAX_INPUT_BYTES) {
                Ok(bytes) => bytes,
                Err(err) => {
                    let _ = write_json_frame(
                        &mut ds,
                        &HookResponse::Rejected {
                            reason: format!("invalid stdin payload: {err}"),
                        },
                        MAX_RESPONSE_BYTES,
                    );
                    return;
                }
            };

            // Determine per-request execution deadline.
            let request_budget = match subcommand.as_str() {
                "deliver" => deliver::wait_limit(
                    context
                        .env_compat(deliver::WAIT_ENV, deliver::LEGACY_WAIT_ENV)
                        .as_deref(),
                )
                .saturating_add(LONG_WAIT_MARGIN),
                "permission-bridge" => permission_bridge::wait_limit(
                    context
                        .env_compat(
                            permission_bridge::WAIT_ENV,
                            permission_bridge::LEGACY_WAIT_ENV,
                        )
                        .as_deref(),
                )
                .saturating_add(LONG_WAIT_MARGIN),
                _ => context
                    .remaining_budget_ms
                    .map(|ms| Duration::from_millis(ms).min(TOTAL_BUDGET))
                    .unwrap_or(TOTAL_BUDGET),
            };
            let request_deadline = Instant::now() + request_budget;

            let response = execute_request_isolated(
                &subcommand,
                argument.as_deref(),
                flag_is_agy,
                stdin_bytes,
                &context,
                request_deadline,
            );

            // Re-wrap stream with the request deadline for writing the reply.
            if let Ok(raw) = ds.get_ref().try_clone() {
                drop(ds);
                let mut reply_stream = DeadlineStream::new(raw, request_deadline);
                let _ = reply_stream.arm();
                let _ = write_json_frame(&mut reply_stream, &response, MAX_RESPONSE_BYTES);
            }
        }
    }
}

/// Executes one hook request inside `hooks::with_request_context` and
/// `std::panic::catch_unwind`, returning a [`HookResponse::Completed`] with
/// exact fail-open semantics.
fn execute_request_isolated(
    subcommand: &str,
    argument: Option<&str>,
    flag_is_agy: bool,
    stdin_bytes: Vec<u8>,
    context: &CallerContext,
    deadline: Instant,
) -> HookResponse {
    let antigravity_env = flag_is_agy
        || hooks::with_request_context(context, Some(deadline), hooks::is_antigravity_env);

    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        hooks::with_request_context(context, Some(deadline), || {
            let mut input =
                match hooks::read_for(subcommand, argument, io::Cursor::new(stdin_bytes)) {
                    Ok(input) => input,
                    Err(error) => {
                        log::warn!(target: "hook", "waylode-hook {subcommand}: {error}");
                        return HookResponse::Completed {
                            exit_code: 0,
                            stdout: if antigravity_env {
                                "{}\n".to_string()
                            } else {
                                String::new()
                            },
                            stderr: String::new(),
                        };
                    }
                };

            if flag_is_agy {
                input.is_agy = true;
            }
            if !input.is_cursor {
                input.host = hooks::effective_host_kind(input.host, antigravity_env);
            }

            if subcommand == "permission-bridge" {
                let stdout = permission_bridge::run(&input)
                    .map(|json| format!("{json}\n"))
                    .unwrap_or_default();
                return HookResponse::Completed {
                    exit_code: 0,
                    stdout,
                    stderr: String::new(),
                };
            }

            match hooks::dispatch(subcommand, argument, &input) {
                Ok(output) => {
                    let output = if hooks::INJECTED_SUBCOMMANDS.contains(&subcommand) {
                        advisory_once::dedupe(subcommand, &input, output)
                    } else {
                        output
                    };
                    let stdout = output
                        .render_for_invocation(subcommand, &input)
                        .map(|json| format!("{json}\n"))
                        .unwrap_or_default();
                    HookResponse::Completed {
                        exit_code: 0,
                        stdout,
                        stderr: String::new(),
                    }
                }
                Err(error @ HookError::Wake(_)) => HookResponse::Completed {
                    exit_code: hooks::diagnostic(&error).exit_code,
                    stdout: String::new(),
                    stderr: format!("{error}"),
                },
                Err(error) => {
                    let diagnostic = hooks::diagnostic(&error);
                    log::log!(target: "hook", diagnostic.level, "{}", diagnostic.line);
                    let stdout = if input.is_antigravity() && diagnostic.exit_code == 0 {
                        "{}\n".to_string()
                    } else {
                        String::new()
                    };
                    HookResponse::Completed {
                        exit_code: diagnostic.exit_code,
                        stdout,
                        stderr: String::new(),
                    }
                }
            }
        })
    }));

    match outcome {
        Ok(resp) => resp,
        Err(_) => {
            log::error!(
                target: "hook-daemon",
                "waylode-hook daemon panicked handling {subcommand}; no decision"
            );
            HookResponse::Completed {
                exit_code: 0,
                stdout: if antigravity_env {
                    "{}\n".to_string()
                } else {
                    String::new()
                },
                stderr: String::new(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::mpsc;

    fn temp_socket_path(label: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::Builder::new()
            .prefix(&format!("wlhd-{label}-"))
            .tempdir()
            .expect("tempdir");
        let path = dir.path().join("hd.sock");
        (dir, path)
    }

    fn start_test_daemon(
        config: DaemonConfig,
    ) -> (
        DaemonHandle,
        std::thread::JoinHandle<Result<DaemonExit, String>>,
    ) {
        let (tx, rx) = mpsc::channel();
        let join = std::thread::spawn(move || run_daemon(config, Some(tx)));
        let handle = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("daemon ready");
        (handle, join)
    }

    #[test]
    fn peer_uid_check_requires_exact_match_and_refuses_none() {
        assert!(peer_uid_matches(Some(1000), 1000));
        assert!(!peer_uid_matches(Some(1001), 1000));
        assert!(!peer_uid_matches(None, 1000));
    }

    #[test]
    fn daemon_rejects_mismatched_uid_connections() {
        let (_dir, sock) = temp_socket_path("uid");
        let mut cfg = DaemonConfig::new(sock.clone());
        cfg.idle_timeout = Duration::from_secs(10);
        cfg.reap_on_exit = false;
        // Require a UID that cannot match this test process's euid.
        cfg.expected_uid = current_euid().wrapping_add(1);

        let (handle, join) = start_test_daemon(cfg);

        // Connect directly: server should close immediately without sending hello.
        let mut stream = UnixStream::connect(&sock).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("timeout");
        let mut buf = [0u8; 16];
        let read = stream.read(&mut buf);
        assert!(
            matches!(read, Ok(0) | Err(_)),
            "mismatched UID should be dropped without hello, got {read:?}"
        );

        handle.request_shutdown();
        assert_eq!(join.join().unwrap().unwrap(), DaemonExit::ShutdownRequested);
    }

    #[test]
    fn daemon_rejects_malformed_and_oversized_frames() {
        let (_dir, sock) = temp_socket_path("frames");
        let mut cfg = DaemonConfig::new(sock.clone());
        cfg.idle_timeout = Duration::from_secs(10);
        cfg.reap_on_exit = false;
        let (handle, join) = start_test_daemon(cfg);

        // 1. Malformed JSON header -> Rejected response.
        {
            let stream = UnixStream::connect(&sock).expect("connect");
            let mut ds = DeadlineStream::new(stream, Instant::now() + Duration::from_secs(2));
            ds.arm().unwrap();
            let hello: ServerHello = read_json_frame(&mut ds, MAX_HELLO_BYTES).unwrap();
            assert_eq!(hello.v, PROTOCOL_VERSION);
            let bad = b"{not-valid-json";
            ds.write_all(&(bad.len() as u32).to_be_bytes()).unwrap();
            ds.write_all(bad).unwrap();
            let resp: HookResponse = read_json_frame(&mut ds, MAX_RESPONSE_BYTES).unwrap();
            assert!(
                matches!(resp, HookResponse::Rejected { .. }),
                "expected Rejected for malformed JSON, got {resp:?}"
            );
        }

        // 2. Oversized stdin length (> MAX_INPUT_BYTES) -> Rejected response.
        {
            let stream = UnixStream::connect(&sock).expect("connect");
            let mut ds = DeadlineStream::new(stream, Instant::now() + Duration::from_secs(2));
            ds.arm().unwrap();
            let _hello: ServerHello = read_json_frame(&mut ds, MAX_HELLO_BYTES).unwrap();
            let meta = RequestMeta::Execute {
                subcommand: "command-gate".to_string(),
                argument: None,
                flag_is_agy: false,
                context: CallerContext::default(),
            };
            write_json_frame(&mut ds, &meta, MAX_META_BYTES).unwrap();
            let oversized = (MAX_INPUT_BYTES as u32) + 1;
            ds.write_all(&oversized.to_be_bytes()).unwrap();
            let resp: HookResponse = read_json_frame(&mut ds, MAX_RESPONSE_BYTES).unwrap();
            assert!(
                matches!(resp, HookResponse::Rejected { .. }),
                "expected Rejected for oversized stdin, got {resp:?}"
            );
        }

        handle.request_shutdown();
        assert_eq!(join.join().unwrap().unwrap(), DaemonExit::ShutdownRequested);
    }

    #[test]
    fn daemon_round_trip_handles_command_gate_collision_guard_and_notify() {
        let (_dir, sock) = temp_socket_path("roundtrip");
        let mut cfg = DaemonConfig::new(sock.clone());
        cfg.idle_timeout = Duration::from_secs(10);
        cfg.reap_on_exit = false;
        let (handle, join) = start_test_daemon(cfg);

        // command-gate on a safe command (non-signal, non-git dir)
        let cg_payload = serde_json::json!({
            "hook_event_name": "PreToolUse",
            "session_id": "test-sess",
            "cwd": "/tmp",
            "tool_name": "Bash",
            "tool_input": { "command": "echo hello" }
        })
        .to_string();
        let outcome = try_remote_at(
            &sock,
            "command-gate",
            None,
            false,
            CallerContext::capture_current(),
            0,
            Some(cg_payload.into_bytes()),
        );
        match outcome {
            ClientOutcome::Handled { exit_code, .. } => assert_eq!(exit_code, 0),
            other => panic!("expected Handled for command-gate, got {other:?}"),
        }

        // collision-guard on a file outside any git repo
        let col_payload = serde_json::json!({
            "hook_event_name": "PreToolUse",
            "session_id": "test-sess",
            "cwd": "/tmp",
            "tool_name": "Edit",
            "tool_input": { "file_path": "/tmp/nonexistent-waylode-test.txt" }
        })
        .to_string();
        let outcome = try_remote_at(
            &sock,
            "collision-guard",
            None,
            false,
            CallerContext::capture_current(),
            0,
            Some(col_payload.into_bytes()),
        );
        match outcome {
            ClientOutcome::Handled { exit_code, .. } => assert_eq!(exit_code, 0),
            other => panic!("expected Handled for collision-guard, got {other:?}"),
        }

        // notify (post_tool_use outside Waylode session -> silent exit 0)
        let mut ctx = CallerContext::capture_current();
        ctx.env.remove(crate::alerts::bridge::SESSION_ENV);
        ctx.env.remove(crate::alerts::bridge::LEGACY_SESSION_ENV);
        let outcome = try_remote_at(
            &sock,
            "notify",
            Some("post_tool_use"),
            false,
            ctx,
            0,
            Some(Vec::new()),
        );
        match outcome {
            ClientOutcome::Handled {
                exit_code,
                stdout,
                stderr,
            } => {
                assert_eq!(exit_code, 0);
                assert!(stdout.is_empty(), "expected empty stdout, got {stdout:?}");
                assert!(stderr.is_empty(), "expected empty stderr, got {stderr:?}");
            }
            other => panic!("expected Handled for notify, got {other:?}"),
        }

        handle.request_shutdown();
        assert_eq!(join.join().unwrap().unwrap(), DaemonExit::ShutdownRequested);
    }

    #[test]
    fn daemon_version_mismatch_falls_back_locally_and_requests_shutdown() {
        let (_dir, sock) = temp_socket_path("ver");
        let mut cfg = DaemonConfig::new(sock.clone());
        cfg.idle_timeout = Duration::from_secs(10);
        cfg.reap_on_exit = false;
        cfg.identity = "waylode-hook 0.0.1-stale\nsubcommands: command-gate\n".to_string();
        let (_handle, join) = start_test_daemon(cfg);

        let outcome = try_remote_at(
            &sock,
            "command-gate",
            None,
            false,
            CallerContext::capture_current(),
            0,
            Some(b"{}".to_vec()),
        );
        assert!(
            matches!(
                outcome,
                ClientOutcome::FallbackLocal {
                    spawn_daemon: true,
                    ..
                }
            ),
            "expected FallbackLocal with spawn_daemon=true on version mismatch, got {outcome:?}"
        );

        // The stale daemon should have received Shutdown and exited cleanly.
        assert_eq!(join.join().unwrap().unwrap(), DaemonExit::ShutdownRequested);
    }

    #[test]
    fn stalled_daemon_times_out_within_caller_budget() {
        let (_dir, sock) = temp_socket_path("stall");
        let listener = local_socket::bind_private(&sock, "stalled test socket").unwrap();
        listener.set_nonblocking(false).unwrap();

        // Spawn a stalled server that accepts, sends a valid hello, reads the
        // request, and then sleeps without replying.
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let hello = ServerHello {
                v: PROTOCOL_VERSION,
                identity: hooks::identity(),
            };
            let _ = write_json_frame(&mut stream, &hello, MAX_HELLO_BYTES);
            std::thread::sleep(Duration::from_secs(2));
        });

        let mut ctx = CallerContext::capture_current();
        ctx.remaining_budget_ms = Some(250);
        let started = Instant::now();
        let outcome = hooks::with_request_context(
            &ctx,
            Some(Instant::now() + Duration::from_millis(250)),
            || {
                try_remote_at(
                    &sock,
                    "command-gate",
                    None,
                    true,
                    ctx.clone(),
                    0,
                    Some(b"{}".to_vec()),
                )
            },
        );
        let elapsed = started.elapsed();
        assert!(
            matches!(outcome, ClientOutcome::TimedOut),
            "expected TimedOut from stalled daemon, got {outcome:?}"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "client waited too long ({elapsed:?}) on stalled daemon"
        );

        let _ = server.join();
    }

    #[test]
    fn daemon_exits_cleanly_after_idle_timeout() {
        let (_dir, sock) = temp_socket_path("idle");
        let mut cfg = DaemonConfig::new(sock.clone());
        cfg.idle_timeout = Duration::from_millis(120);
        cfg.reap_on_exit = false;

        let started = Instant::now();
        let (_handle, join) = start_test_daemon(cfg);
        let exit = join.join().unwrap().unwrap();
        let elapsed = started.elapsed();

        assert_eq!(exit, DaemonExit::IdleTimeout);
        assert!(
            elapsed >= Duration::from_millis(100) && elapsed < Duration::from_secs(3),
            "unexpected idle exit time: {elapsed:?}"
        );
        assert!(
            !sock.exists(),
            "daemon should remove its socket file on clean idle exit"
        );
    }

    #[test]
    fn signal_guard_via_daemon_uses_caller_pid_and_env_not_daemon_globals() {
        let (_dir, sock) = temp_socket_path("sigguard");
        let mut cfg = DaemonConfig::new(sock.clone());
        cfg.idle_timeout = Duration::from_secs(10);
        cfg.reap_on_exit = false;
        let (handle, join) = start_test_daemon(cfg);

        // Use a distinctive HOME in the caller's environment snapshot that does
        // NOT exist in the daemon's environment, and a synthetic caller PID.
        // `pkill -f "$HOME"` expands `$HOME` from the caller's env snapshot;
        // if `$HOME` were unset in the caller snapshot, signal_guard would Ask
        // because of an unexpanded variable, whereas with `HOME` set to a
        // unique token matching nothing it evaluates cleanly!
        let mut env = BTreeMap::new();
        env.insert(
            "HOME".to_string(),
            "/nonexistent-waylode-caller-home-9f8e7d6c".to_string(),
        );
        let ctx_with_home = CallerContext {
            caller_pid: Some(424_242),
            caller_ppid: Some(424_241),
            env,
            has_env_snapshot: true,
            cwd: Some("/tmp".to_string()),
            entry_seq: Some(1),
            remaining_budget_ms: Some(5000),
        };

        // Case 1: Caller has HOME set in snapshot -> `$HOME` expands to the
        // unique nonexistent path -> signal_guard does NOT ask about unexpanded `$HOME`.
        let payload = serde_json::json!({
            "hook_event_name": "PreToolUse",
            "session_id": "test-sig",
            "cwd": "/tmp",
            "tool_name": "Bash",
            "tool_input": { "command": "pkill -f \"$HOME\"" }
        })
        .to_string();
        let outcome_with_home = try_remote_at(
            &sock,
            "command-gate",
            None,
            false,
            ctx_with_home,
            0,
            Some(payload.as_bytes().to_vec()),
        );
        let stdout_with_home = match outcome_with_home {
            ClientOutcome::Handled {
                exit_code, stdout, ..
            } => {
                assert_eq!(exit_code, 0);
                stdout
            }
            other => panic!("expected Handled, got {other:?}"),
        };

        // Case 2: Caller has NO HOME in snapshot (`has_env_snapshot = true`,
        // empty env), even though the daemon process itself DOES have `HOME`
        // set in `std::env`! Signal Guard MUST NOT fall back to the daemon's
        // `HOME`; it must treat `$HOME` as unknown/dynamic and emit an Ask!
        let ctx_without_home = CallerContext {
            caller_pid: Some(424_243),
            caller_ppid: Some(424_241),
            env: BTreeMap::new(),
            has_env_snapshot: true,
            cwd: Some("/tmp".to_string()),
            entry_seq: Some(2),
            remaining_budget_ms: Some(5000),
        };
        let outcome_without_home = try_remote_at(
            &sock,
            "command-gate",
            None,
            false,
            ctx_without_home,
            0,
            Some(payload.into_bytes()),
        );
        let stdout_without_home = match outcome_without_home {
            ClientOutcome::Handled {
                exit_code, stdout, ..
            } => {
                assert_eq!(exit_code, 0);
                stdout
            }
            other => panic!("expected Handled, got {other:?}"),
        };

        // With HOME missing in caller snapshot, signal_guard must Ask (not read daemon's HOME).
        assert!(
            stdout_without_home.contains("\"permissionDecision\":\"ask\""),
            "expected signal_guard to Ask when caller snapshot omits HOME (must not leak daemon HOME), got: {stdout_without_home:?}"
        );
        assert!(
            !stdout_with_home.contains("\"permissionDecision\":\"ask\"")
                || stdout_with_home != stdout_without_home,
            "caller snapshot with HOME should differ from empty snapshot; with_home={stdout_with_home:?}, without_home={stdout_without_home:?}"
        );

        // Direct verification that gather_with_self_pid uses caller_pid, not std::process::id().
        let daemon_pid = i32::try_from(std::process::id()).unwrap();
        let fake_caller_pid = daemon_pid.wrapping_add(12345);
        let ctx_pid = CallerContext {
            caller_pid: Some(fake_caller_pid as u32),
            has_env_snapshot: true,
            ..Default::default()
        };
        let gathered = hooks::with_request_context(&ctx_pid, None, || {
            let p = hooks::signal_guard::plan("pkill -f some_unique_pattern_xyz");
            hooks::signal_guard::gather(&p).expect("gather")
        });
        assert_eq!(
            gathered.self_pid, fake_caller_pid,
            "signal_guard::gather must use caller_pid, not daemon std::process::id()"
        );

        handle.request_shutdown();
        assert_eq!(join.join().unwrap().unwrap(), DaemonExit::ShutdownRequested);
    }
}
