//! GitPulse MCP Server.
//!
//! JSON-RPC over stdio. Protocol and tools live in `waylode_lib::mcp` so the
//! desktop app and this binary cannot advertise different catalogs; this file
//! is only the transport, and it exists to make four failure modes survivable.
//!
//! What a naive `for line in stdin.lock().lines()` loop did, all measured:
//!
//! * one non-UTF-8 byte ended the loop and the process exited **0**, so the
//!   supervising client recorded a clean shutdown and every queued request
//!   behind that byte was discarded;
//! * 600 MiB of newline-free input took the process from 10 MiB to 616 MiB
//!   resident, because `lines()` buffers until it finds a newline;
//! * one slow call blocked every other request — a trivial `tools/list` queued
//!   behind a stalled `gitpulse_status` got no answer in a 12-second window,
//!   and the worst case is minutes;
//! * `let _ = writeln!(..)` discarded the broken-pipe error, so a server whose
//!   client had gone away kept executing requests and spawning git for nobody.
//!
//! So: frames are read bounded ([`waylode_lib::ndjson`]), a bad frame is
//! answered and skipped rather than fatal, each request runs on its own thread
//! under a deadline and a panic guard, and a failed write ends the session.
//!
//! Not every failed write is the client's doing, and the wire tells them apart:
//!
//! * a response past [`mcp::MAX_FRAME_BYTES`] is the *request's* problem. It is
//!   replaced by an error for that id (`bytes` and `cap` in its data) and the
//!   session keeps serving. This used to end the session with exit 0 and no
//!   answer at all. The library budgets its results well below the frame, so
//!   this is the backstop for what a budget did not foresee. If the id alone
//!   makes that error too big, it goes out with `id: null`, as JSON-RPC says of
//!   an error whose request id cannot be used;
//! * a closed pipe (EPIPE) is the client gone: the session ends at once;
//! * a write that takes longer than `GITPULSE_MCP_WRITE_TIMEOUT_MS` (default
//!   10 s, it was a fixed 1 s) means the client stopped reading. A partial line
//!   may already be on the pipe, so the session ends rather than resume
//!   mid-line. A reader that pauses for a second or two survives. While a write
//!   is stalled, the read loop and the deadline watchdog (which answer through
//!   the same single writer) wait behind it, for up to that window.
//!
//! `GITPULSE_MCP_MAX_RESPONSE_BYTES` lowers the response cap, for tests and
//! diagnosis only: it is clamped to the frame and never raises it.

use std::io::{self, BufReader, Read};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use waylode_lib::mcp::resources;
use waylode_lib::mcp::{self, Accepted, Era, JsonRpcRequest, JsonRpcResponse, Ready};
use waylode_lib::ndjson;

/// Largest single JSON-RPC message accepted: [`mcp::MAX_FRAME_BYTES`], the
/// figure every result budget in the library is derived from. A legitimate
/// request is kilobytes; anything near this is a wedged or hostile peer, and the
/// frame is dropped rather than buffered.
const MAX_FRAME_BYTES: usize = mcp::MAX_FRAME_BYTES;

/// A test and diagnostic knob: lowers the size past which a *response* is
/// replaced by an error for its request (see [`Wire::send`]). It can only
/// lower the backstop (a larger value is clamped to [`MAX_FRAME_BYTES`]) and
/// never touches the result budgets, which stay derived from the real frame.
const MAX_RESPONSE_ENV: &str = "WAYLODE_MCP_MAX_RESPONSE_BYTES";
const LEGACY_MAX_RESPONSE_ENV: &str = "GITPULSE_MCP_MAX_RESPONSE_BYTES";

/// How long a response may take to leave the process before the client is
/// judged stalled. A reader that merely pauses (a busy host, a debugger)
/// recovers inside this; one that never reads does not, and the session ends.
const DEFAULT_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT_ENV: &str = "WAYLODE_MCP_WRITE_TIMEOUT_MS";
const LEGACY_WRITE_TIMEOUT_ENV: &str = "GITPULSE_MCP_WRITE_TIMEOUT_MS";

/// How long one request may run before the client is told it was abandoned.
///
/// This does not stop the work — a thread cannot be cancelled from outside, and
/// the git subprocesses underneath have their own 90 s ceilings. What it stops
/// is the *client* waiting: the answer goes out at the deadline and the server
/// keeps serving. Overridable so the stress tests do not have to wait a minute
/// to observe the behaviour.
const DEFAULT_CALL_BUDGET: Duration = Duration::from_millis(mcp::DEFAULT_CALL_BUDGET_MS);
const CALL_BUDGET_ENV: &str = mcp::CALL_BUDGET_ENV;

/// Requests allowed to be executing at once. Past this the server says so
/// instead of spawning unbounded threads: a client that pipelines faster than
/// the disk can answer must be refused, not absorbed. Blocking peer waits
/// (`gitpulse_agent_wait`) are further capped at [`mcp::MAX_WAIT_CALLS`] (`4`)
/// so parked waiters can never starve ordinary tool calls.
const MAX_IN_FLIGHT: usize = 32;

/// Longest the watchdog sleeps with nothing pending, so a broken wire still
/// ends its thread eventually. Everything else wakes it: a new request
/// notifies it, and a pending one bounds its sleep by its own deadline.
///
/// It used to wake every 100 ms whatever was pending, as did the input loop.
/// One server per agent session, and 74 of them were alive on one host after
/// three days — about 1,500 timer wakeups a second spent watching nothing.
const WATCHDOG_IDLE_RECHECK: Duration = Duration::from_secs(30);

/// Grace past the budget for the shutdown drain, so a worker the watchdog
/// already answered for has time to release its slot.
const DRAIN_GRACE: Duration = Duration::from_millis(100);

/// Polling interval for the two places that wait on `in_flight`: shutdown
/// drain, and the concurrency ceiling. Both are off the hot path.
const SLOT_POLL: Duration = Duration::from_millis(2);

/// How long an idle worker thread in the bounded MCP worker pool waits for
/// another request before retiring so idle servers hold zero worker threads.
const WORKER_IDLE_TIMEOUT: Duration = Duration::from_secs(15);

/// How often an idle server checks whether its binary on disk was replaced or
/// its parent process died when running in timer fallback mode (non-Unix or
/// when OS-native watchers are unavailable).
const DEFAULT_IDLE_POLL: Duration = Duration::from_secs(2);
const IDLE_POLL_ENV: &str = "WAYLODE_MCP_IDLE_POLL_MS";

fn idle_poll_interval() -> Duration {
    millis_from_env(IDLE_POLL_ENV, "GITPULSE_MCP_IDLE_POLL_MS")
        .map(|d| d.max(Duration::from_millis(50)))
        .unwrap_or(DEFAULT_IDLE_POLL)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BinaryIdentity {
    path: std::path::PathBuf,
    modified: Option<std::time::SystemTime>,
    len: u64,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

impl BinaryIdentity {
    fn from_path(path: std::path::PathBuf) -> Option<Self> {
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

    fn current() -> Option<Self> {
        let exe = std::env::current_exe().ok()?;
        Self::from_path(exe)
    }

    fn changed_on_disk(&self) -> bool {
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

#[derive(Debug, Clone, Copy)]
struct ParentWatcher {
    #[cfg(unix)]
    initial_ppid: i32,
    #[cfg(unix)]
    initial_start_us: Option<u64>,
}

impl ParentWatcher {
    fn current() -> Self {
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

    fn parent_died(&self) -> bool {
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

fn call_budget() -> Duration {
    millis_from_env(CALL_BUDGET_ENV, mcp::LEGACY_CALL_BUDGET_ENV).unwrap_or(DEFAULT_CALL_BUDGET)
}

fn write_timeout() -> Duration {
    millis_from_env(WRITE_TIMEOUT_ENV, LEGACY_WRITE_TIMEOUT_ENV).unwrap_or(DEFAULT_WRITE_TIMEOUT)
}

/// Longest either window may be set to. A value past it is clamped, not
/// honoured: an unbounded write window is a session hung on a reader that
/// stopped reading, and an unbounded call budget is a request nobody answers.
const MAX_ENV_WINDOW: Duration = Duration::from_secs(10 * 60);

/// A positive millisecond count from the environment, at most
/// [`MAX_ENV_WINDOW`]; zero and anything unparseable are unset.
fn millis_from_env(primary: &str, legacy: &str) -> Option<Duration> {
    waylode_lib::env_compat::var_compat(primary, legacy)
        .and_then(|raw| raw.parse::<u64>().ok())
        .filter(|ms| *ms > 0)
        .map(|ms| Duration::from_millis(ms).min(MAX_ENV_WINDOW))
}

/// The largest response line written, [`MAX_RESPONSE_ENV`] included.
fn response_cap() -> usize {
    waylode_lib::env_compat::var_compat(MAX_RESPONSE_ENV, LEGACY_MAX_RESPONSE_ENV)
        .and_then(|raw| raw.parse::<usize>().ok())
        .filter(|bytes| *bytes > 0)
        .map_or(MAX_FRAME_BYTES, |bytes| bytes.min(MAX_FRAME_BYTES))
}

/// The single writer. Every response goes through here so concurrent workers
/// cannot interleave bytes into the same line.
struct Wire {
    out: Result<waylode_lib::output::BoundedOutput, io::Error>,
    /// Largest line (newline included) this wire writes. A response past it is
    /// replaced by an error for its own request rather than written.
    cap: usize,
    broken: AtomicBool,
    /// The input loop's channel, poked when the wire breaks so a reader
    /// blocked waiting for the host wakes at once instead of polling the flag.
    input_wake: Mutex<Option<mpsc::SyncSender<io::Result<Vec<u8>>>>>,
    /// Write end of the OS multiplexer's self-pipe (`-1` when unset), poked
    /// when the wire breaks so `poll`/`kevent` wakes immediately.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    input_wake_fd: std::sync::atomic::AtomicI32,
}

impl Wire {
    fn new() -> Self {
        Self::to(io::stdout())
    }

    fn to(writer: impl io::Write + Send + 'static) -> Self {
        Self::with_limits(writer, response_cap(), write_timeout())
    }

    fn with_limits(writer: impl io::Write + Send + 'static, cap: usize, timeout: Duration) -> Self {
        Self {
            out: waylode_lib::output::BoundedOutput::new(
                writer,
                "waylode-mcp-stdout",
                cap,
                timeout,
            ),
            cap,
            broken: AtomicBool::new(false),
            input_wake: Mutex::new(None),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            input_wake_fd: std::sync::atomic::AtomicI32::new(-1),
        }
    }

    /// Records that nothing more can be written, then wakes the input loop.
    ///
    /// The flag is set first, so a reader that misses the poke (its channel
    /// was full) finds it on its next pass instead of blocking for good.
    fn mark_broken(&self) {
        self.broken.store(true, Ordering::Release);
        if let Ok(guard) = self.input_wake.lock() {
            if let Some(sender) = guard.as_ref() {
                let _ = sender.try_send(Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "stdout unavailable; input cancelled",
                )));
            }
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let fd = self.input_wake_fd.load(Ordering::Acquire);
            if fd >= 0 {
                let byte: u8 = 1;
                let _ = unsafe { libc::write(fd, (&byte as *const u8).cast(), 1) };
            }
        }
    }

    /// Write one response. Returns false once the pipe is gone.
    ///
    /// The error is acted on rather than discarded: Rust ignores SIGPIPE, so a
    /// dropped write is invisible unless it is checked, and a server that keeps
    /// working after its client has closed the pipe is burning CPU and spawning
    /// git processes whose output nobody will ever read.
    fn send(&self, response: &JsonRpcResponse) -> bool {
        if self.broken.load(Ordering::Relaxed) {
            return false;
        }
        // Serializing a response built only from `Value`s cannot fail, but
        // saying so in a fallback beats an `unwrap` that would take the process
        // down if that ever stopped being true.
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
        let out = match &self.out {
            Ok(out) => out,
            Err(error) => {
                log::error!(target: "mcp", "stdout worker could not start: {error}");
                self.mark_broken();
                return false;
            }
        };
        // A response too big to write is the request's problem, not the
        // wire's: answer that id with an error that says how big it was, and
        // keep serving. The compare-and-swap that let this response through
        // is already spent, so the request is still answered exactly once.
        let size = line.len() + 1;
        let line = if size > self.cap {
            match self.refusal(&response.id, size) {
                Some(refusal) => refusal,
                None => return true,
            }
        } else {
            line
        };
        let mut written = out.write(format!("{line}\n").as_bytes());
        if written
            .as_ref()
            .is_err_and(|error| error.kind() == io::ErrorKind::InvalidInput)
        {
            // The output's own bound disagreed with ours. It refuses before it
            // writes a byte, so the sink is still usable: say so to the
            // request instead of ending the session.
            match self.refusal(&response.id, size) {
                Some(refusal) => written = out.write(format!("{refusal}\n").as_bytes()),
                None => return true,
            }
        }
        match written {
            Ok(()) => true,
            Err(error) => {
                self.fail(&error);
                false
            }
        }
    }

    /// The error that stands in for a response of `bytes` that cannot be
    /// written, as a line; `None` when even that does not fit, in which case the
    /// request goes unanswered and the session keeps running.
    ///
    /// The error names the request. When the id alone makes the error too big
    /// (a client may send an id of any size up to the frame), the error is
    /// sent with `id: null` instead, as JSON-RPC prescribes for an error whose
    /// request id cannot be determined: the client learns that a response was
    /// refused, and the session is not left silent.
    fn refusal(&self, id: &Value, bytes: usize) -> Option<String> {
        let shown: String = id.to_string().chars().take(64).collect();
        log::warn!(
            target: "mcp",
            "response for request {shown} is {bytes} bytes, past the {} byte cap; answering with an error",
            self.cap
        );
        for answering in [id, &Value::Null] {
            let refusal = mcp::err(
                answering.clone(),
                -32603,
                format!("response is {bytes} bytes; the frame cap is {}", self.cap),
                Some(json!({ "bytes": bytes, "cap": self.cap })),
            );
            if let Ok(line) = serde_json::to_string(&refusal) {
                if line.len() < self.cap {
                    return Some(line);
                }
            }
        }
        log::error!(
            target: "mcp",
            "the error for oversized request {shown} does not fit the {} byte cap either; dropped",
            self.cap
        );
        None
    }

    /// Ends the session after a write that may have left a partial line on the
    /// pipe: the stream cannot be resynchronized, so nothing more is written.
    fn fail(&self, error: &io::Error) {
        match error.kind() {
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => log::warn!(
                target: "mcp",
                "client stalled: {error}; ending the session (raise {WRITE_TIMEOUT_ENV} for a slower reader)"
            ),
            _ => log::warn!(target: "mcp", "stdout failed: {error}; stopping without retry"),
        }
        self.mark_broken();
    }
}

/// One request the watchdog is holding a deadline for.
struct Pending {
    deadline: Instant,
    /// Set by whichever of the worker and the watchdog answers first, so the
    /// other stays silent. A client must never see two responses for one id.
    answered: Arc<AtomicBool>,
    timeout_response: JsonRpcResponse,
}

/// The requests the watchdog holds deadlines for, and what wakes it.
#[derive(Default)]
struct Watchlist {
    queue: Mutex<Vec<Pending>>,
    /// Notified on every new entry, so the watchdog re-plans its sleep.
    changed: Condvar,
}

impl Watchlist {
    /// Registers `entry`; false when the lock is poisoned and it was not.
    fn push(&self, entry: Pending) -> bool {
        let Ok(mut queue) = self.queue.lock() else {
            return false;
        };
        queue.push(entry);
        drop(queue);
        self.changed.notify_one();
        true
    }
}

/// Answers any request past its deadline and drops it from the registry.
///
/// One thread for the whole process, rather than a timer per request. It
/// sleeps until the earliest unanswered deadline — or, with none, until a new
/// request arrives — so an idle server costs no wakeups and an overdue
/// request is answered at its deadline rather than up to a tick late.
fn spawn_watchdog(watchlist: Arc<Watchlist>, wire: Arc<Wire>) {
    let _ = waylode_lib::supervisor::spawn_service("mcp-watchdog", move || {
        let Ok(mut queue) = watchlist.queue.lock() else {
            return;
        };
        loop {
            if wire.broken.load(Ordering::Acquire) {
                return;
            }
            let now = Instant::now();
            let mut expired: Vec<JsonRpcResponse> = Vec::new();
            queue.retain(|entry| {
                if entry.answered.load(Ordering::Acquire) {
                    return false;
                }
                if now < entry.deadline {
                    return true;
                }
                // The worker may be answering right now; only one of us wins.
                if entry
                    .answered
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    expired.push(entry.timeout_response.clone());
                }
                false
            });
            if !expired.is_empty() {
                // Never write to the wire holding the lock a dispatch needs.
                drop(queue);
                for response in &expired {
                    log::warn!(target: "mcp", "abandoned a request past its budget: {}", response.id);
                    // The work keeps running; `in_flight` is released by the
                    // worker when it eventually finishes, so an abandoned call
                    // still occupies a slot and a storm of them is refused
                    // rather than piling up.
                    let _ = wire.send(response);
                }
                queue = match watchlist.queue.lock() {
                    Ok(queue) => queue,
                    Err(_) => return,
                };
                continue;
            }
            let sleep = queue
                .iter()
                .map(|entry| entry.deadline.saturating_duration_since(now))
                .min()
                .unwrap_or(WATCHDOG_IDLE_RECHECK)
                .min(WATCHDOG_IDLE_RECHECK);
            queue = match watchlist.changed.wait_timeout(queue, sleep) {
                Ok((queue, _)) => queue,
                Err(_) => return,
            };
        }
    });
}

struct WorkerPoolState {
    queue: std::collections::VecDeque<Box<dyn FnOnce() + Send>>,
    total_workers: usize,
    idle_workers: usize,
    spawned_threads: usize,
    shutdown: bool,
}

/// Bounded worker pool capped at `max_workers` (`MAX_IN_FLIGHT`) that reuses
/// warm threads across bursty requests and retires idle threads after
/// `idle_timeout` so idle servers hold zero worker threads.
struct WorkerPool {
    max_workers: usize,
    idle_timeout: Duration,
    inner: Arc<(Mutex<WorkerPoolState>, Condvar)>,
}

impl WorkerPool {
    fn new(max_workers: usize, idle_timeout: Duration) -> Self {
        Self {
            max_workers: max_workers.max(1),
            idle_timeout,
            inner: Arc::new((
                Mutex::new(WorkerPoolState {
                    queue: std::collections::VecDeque::new(),
                    total_workers: 0,
                    idle_workers: 0,
                    spawned_threads: 0,
                    shutdown: false,
                }),
                Condvar::new(),
            )),
        }
    }

    fn submit(&self, work: Box<dyn FnOnce() + Send>) -> io::Result<()> {
        let (lock, cvar) = &*self.inner;
        let mut state = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.shutdown {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "mcp worker pool shut down",
            ));
        }
        state.queue.push_back(work);
        if state.idle_workers > 0 {
            cvar.notify_one();
            return Ok(());
        }
        if state.total_workers < self.max_workers {
            state.total_workers += 1;
            state.spawned_threads += 1;
            let shared = Arc::clone(&self.inner);
            let idle_timeout = self.idle_timeout;
            drop(state);
            if let Err(error) = waylode_lib::supervisor::spawn_once(
                "mcp-request",
                "mcp request worker",
                move || worker_pool_loop(shared, idle_timeout),
            ) {
                let mut state = lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.total_workers = state.total_workers.saturating_sub(1);
                if state.total_workers == 0 {
                    let _ = state.queue.pop_back();
                    return Err(error);
                }
                cvar.notify_one();
            }
            return Ok(());
        }
        cvar.notify_one();
        Ok(())
    }

    fn shutdown(&self) {
        let (lock, cvar) = &*self.inner;
        let mut state = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.shutdown = true;
        cvar.notify_all();
    }

    #[cfg(test)]
    fn stats(&self) -> (usize, usize, usize) {
        let (lock, _) = &*self.inner;
        let state = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (
            state.total_workers,
            state.idle_workers,
            state.spawned_threads,
        )
    }
}

fn worker_pool_loop(shared: Arc<(Mutex<WorkerPoolState>, Condvar)>, idle_timeout: Duration) {
    let (lock, cvar) = &*shared;
    loop {
        let work = {
            let mut state = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            loop {
                if let Some(work) = state.queue.pop_front() {
                    break Some(work);
                }
                if state.shutdown {
                    state.total_workers = state.total_workers.saturating_sub(1);
                    return;
                }
                state.idle_workers += 1;
                let (next_state, wait_res) = cvar
                    .wait_timeout(state, idle_timeout)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state = next_state;
                state.idle_workers = state.idle_workers.saturating_sub(1);
                if let Some(work) = state.queue.pop_front() {
                    break Some(work);
                }
                if state.shutdown || wait_res.timed_out() {
                    state.total_workers = state.total_workers.saturating_sub(1);
                    return;
                }
            }
        };
        if let Some(work) = work {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
        }
    }
}

/// Fast metadata methods answered inline without occupying a worker thread.
fn is_inline_method(ready: &Ready) -> bool {
    matches!(ready.method(), "ping" | "tools/list")
}

/// Run one accepted request on the bounded worker pool, under a panic guard.
fn dispatch(
    pool: &WorkerPool,
    ready: Ready,
    wire: Arc<Wire>,
    watchlist: Arc<Watchlist>,
    in_flight: Arc<AtomicUsize>,
    budget: Duration,
) {
    dispatch_with(
        |work| pool.submit(work),
        ready,
        wire,
        watchlist,
        in_flight,
        budget,
    );
}

/// [`dispatch`], with the thread start passed in so a failed start — the
/// process is out of threads — can be exercised.
fn dispatch_with(
    spawn: impl FnOnce(Box<dyn FnOnce() + Send>) -> io::Result<()>,
    ready: Ready,
    wire: Arc<Wire>,
    watchlist: Arc<Watchlist>,
    in_flight: Arc<AtomicUsize>,
    budget: Duration,
) {
    let answered = Arc::new(AtomicBool::new(false));
    let timeout_response = ready.timed_out(budget);
    let panicked = ready.panicked();
    let unstarted = ready.unstarted();
    if !watchlist.push(Pending {
        deadline: Instant::now() + budget,
        answered: Arc::clone(&answered),
        timeout_response,
    }) {
        let _ = wire.send(&panicked);
        in_flight.fetch_sub(1, Ordering::AcqRel);
        return;
    }

    let worker_answered = Arc::clone(&answered);
    let worker_in_flight = Arc::clone(&in_flight);
    let worker_wire = Arc::clone(&wire);
    let spawned = spawn(Box::new(move || {
        // Without this a panic anywhere under a tool call takes the whole
        // process with it, and the client sees a dead server rather than a
        // failed call. `install_panic_hook` only logs; it does not unwind.
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| mcp::run(ready)));
        let response = match outcome {
            Ok(response) => response,
            Err(_) => panicked,
        };
        if worker_answered
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            worker_wire.send(&response);
        }
        worker_in_flight.fetch_sub(1, Ordering::AcqRel);
    }));

    if let Err(error) = spawned {
        // Out of threads. The closure that held the request's answers is gone
        // with the failed spawn, and the watchdog skips an answered entry, so
        // the reply must be sent here or the client waits for nothing.
        if answered
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            log::error!(target: "mcp", "could not spawn a worker thread: {error}");
            let _ = wire.send(&unstarted);
        }
        in_flight.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Recover the `id` from a message that failed to deserialize.
///
/// Without this the error response carries `id: null` and the client's pending
/// entry for the real id never resolves — it hangs until its own timeout. The
/// code matters too: well-formed JSON that merely fails the request schema is
/// `-32600 Invalid Request`, not `-32700 Parse error`.
fn malformed(line: &str) -> Option<JsonRpcResponse> {
    match serde_json::from_str::<Value>(line) {
        Err(error) => Some(mcp::err(
            Value::Null,
            -32700,
            format!("Parse error: {error}"),
            None,
        )),
        Ok(value) => {
            // A batch is an array. JSON-RPC batching is not part of MCP, and
            // answering with `id: null` would leave every id in the batch
            // unresolved, so say what happened.
            if value.is_array() {
                return Some(mcp::err(
                    Value::Null,
                    -32600,
                    "Invalid Request: JSON-RPC batching is not supported; send one message per line",
                    None,
                ));
            }
            let id = value.get("id").cloned().unwrap_or(Value::Null);
            // A message with no `id` that also fails to deserialize is a
            // malformed notification. JSON-RPC forbids answering a
            // notification, and an unsolicited `id: null` error would confuse a
            // client more than silence.
            if id.is_null() && value.get("id").is_none() {
                log::warn!(target: "mcp", "dropped a malformed notification");
                return None;
            }
            Some(mcp::err(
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

/// Why the read loop stopped. Reported through the exit code so a supervisor
/// can tell a clean shutdown from a fault — the distinction the old loop lost
/// by exiting 0 on a bad byte.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Stop {
    /// stdin reached end of file: the client's documented shutdown signal.
    EndOfInput,
    /// stdout could not be written: the client is gone.
    ClientGone,
    /// Executable on disk changed (replaced/upgraded); retiring cleanly so the
    /// host respawns the new binary.
    BinaryReplaced,
    /// Parent process exited (reparented or PID gone); retiring cleanly so
    /// stale `waylode-mcp` PIDs do not accumulate.
    ParentGone,
    /// stdin itself failed.
    StreamFault(String),
}

const RETIRE_NONE: u8 = 0;
const RETIRE_BINARY_REPLACED: u8 = 1;
const RETIRE_PARENT_GONE: u8 = 2;

#[derive(Clone)]
struct LifecycleGuard {
    retire_check: Arc<dyn Fn() -> Option<Stop> + Send + Sync>,
    at_frame_boundary: Arc<AtomicBool>,
    retire_reason: Arc<std::sync::atomic::AtomicU8>,
    poll_interval: Duration,
}

impl LifecycleGuard {
    fn with_check(
        poll_interval: Duration,
        retire_check: impl Fn() -> Option<Stop> + Send + Sync + 'static,
    ) -> Self {
        Self {
            retire_check: Arc::new(retire_check),
            at_frame_boundary: Arc::new(AtomicBool::new(true)),
            retire_reason: Arc::new(std::sync::atomic::AtomicU8::new(RETIRE_NONE)),
            poll_interval,
        }
    }

    fn live() -> Self {
        let bin = BinaryIdentity::current();
        let parent = ParentWatcher::current();
        Self::with_check(idle_poll_interval(), move || {
            if parent.parent_died() {
                return Some(Stop::ParentGone);
            }
            if bin.as_ref().is_some_and(BinaryIdentity::changed_on_disk) {
                return Some(Stop::BinaryReplaced);
            }
            None
        })
    }

    fn check_now(&self) -> Option<Stop> {
        (self.retire_check)()
    }

    fn note_retire(&self, stop: &Stop) {
        let code = match stop {
            Stop::BinaryReplaced => RETIRE_BINARY_REPLACED,
            Stop::ParentGone => RETIRE_PARENT_GONE,
            _ => return,
        };
        self.retire_reason.store(code, Ordering::Release);
    }

    fn take_retire(&self) -> Option<Stop> {
        match self.retire_reason.load(Ordering::Acquire) {
            RETIRE_BINARY_REPLACED => Some(Stop::BinaryReplaced),
            RETIRE_PARENT_GONE => Some(Stop::ParentGone),
            _ => None,
        }
    }
}

/// One bounded reader worker lets a failed output cancel the main input loop
/// even when the host never closes stdin. Between frames (`at_frame_boundary`)
/// it checks parent liveness and binary identity on each bounded idle poll so
/// stale or replaced `waylode-mcp` processes retire cleanly.
struct HostInput {
    receiver: mpsc::Receiver<io::Result<Vec<u8>>>,
    buffered: io::Cursor<Vec<u8>>,
    wire: Arc<Wire>,
    lifecycle: LifecycleGuard,
}

impl HostInput {
    fn new(wire: Arc<Wire>, lifecycle: LifecycleGuard) -> io::Result<Self> {
        let (sender, receiver) = mpsc::sync_channel(2);
        if let Ok(mut wake) = wire.input_wake.lock() {
            *wake = Some(sender.clone());
        }
        waylode_lib::supervisor::spawn_once("waylode-mcp-stdin", "mcp stdin reader", move || {
            // `Wire` keeps a sender clone to wake the reader, so the
            // channel cannot report this worker's death by disconnecting.
            // Whatever ends the loop — EOF, an error, a panic — the reader
            // must still get a last message, or it blocks for good.
            //
            // A blocking `send`, not `try_send`: with the channel full the
            // poke would be dropped and the reader, once it drained the
            // queued chunks, would wait forever. Blocking cannot deadlock —
            // it waits only while the reader has chunks left to take, and
            // fails at once if the reader is gone.
            struct LastWord(Option<mpsc::SyncSender<io::Result<Vec<u8>>>>);
            impl Drop for LastWord {
                fn drop(&mut self) {
                    if let Some(sender) = self.0.take() {
                        let _ = sender.send(Err(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "stdin worker stopped without EOF",
                        )));
                    }
                }
            }
            let mut last_word = LastWord(Some(sender.clone()));
            let stdin = io::stdin();
            let mut input = stdin.lock();
            let mut bytes = [0; 8192];
            loop {
                let (message, done) = match input.read(&mut bytes) {
                    Ok(count) => (Ok(bytes[..count].to_vec()), count == 0),
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => (Err(error), true),
                };
                let delivered = sender.send(message).is_ok();
                if delivered && done {
                    // The terminal message (EOF or the error) is out.
                    last_word.0 = None;
                }
                if !delivered || done {
                    break;
                }
            }
        })?;
        Ok(Self {
            receiver,
            buffered: io::Cursor::new(Vec::new()),
            wire,
            lifecycle,
        })
    }
}

impl Read for HostInput {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        loop {
            if self.wire.broken.load(Ordering::Relaxed) {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "stdout unavailable; input cancelled",
                ));
            }
            let count = self.buffered.read(bytes)?;
            if count > 0 {
                self.lifecycle
                    .at_frame_boundary
                    .store(false, Ordering::Release);
                return Ok(count);
            }
            // Wait up to `poll_interval` so idle sessions still notice parent
            // death or an on-disk binary upgrade without tight polling.
            match self.receiver.recv_timeout(self.lifecycle.poll_interval) {
                Ok(Ok(chunk)) if chunk.is_empty() => return Ok(0),
                Ok(Ok(chunk)) => self.buffered = io::Cursor::new(chunk),
                Ok(Err(error)) => return Err(error),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if self.lifecycle.at_frame_boundary.load(Ordering::Acquire) {
                        if let Some(stop) = self.lifecycle.check_now() {
                            self.lifecycle.note_retire(&stop);
                            return Err(io::Error::new(
                                io::ErrorKind::ConnectionAborted,
                                "server retiring cleanly",
                            ));
                        }
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "stdin worker stopped without EOF",
                    ))
                }
            }
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OsWaitEvent {
    StdinReady,
    WakePipe,
    ParentGone,
    BinaryReplaced,
}

#[cfg(target_os = "linux")]
struct OsEventWaiter {
    stdin_fd: i32,
    wake_read_fd: i32,
    wake_write_fd: i32,
    pidfd: Option<i32>,
    inotify_fd: i32,
    binary: Option<BinaryIdentity>,
    parent_exited_early: bool,
}

#[cfg(target_os = "linux")]
impl OsEventWaiter {
    fn new(stdin_fd: i32, parent_pid: i32, binary: Option<BinaryIdentity>) -> io::Result<Self> {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        let mut pipe_fds = [-1i32; 2];
        if unsafe { libc::pipe2(pipe_fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let wake_read_fd = pipe_fds[0];
        let wake_write_fd = pipe_fds[1];

        let mut parent_exited_early = false;
        let pidfd = if parent_pid > 1 {
            let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, parent_pid, 0 as libc::c_uint) };
            if fd < 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::ESRCH) {
                    parent_exited_early = true;
                    None
                } else {
                    unsafe {
                        libc::close(wake_read_fd);
                        libc::close(wake_write_fd);
                    }
                    return Err(err);
                }
            } else {
                // Close FD on exec.
                unsafe {
                    libc::fcntl(fd as i32, libc::F_SETFD, libc::FD_CLOEXEC);
                }
                Some(fd as i32)
            }
        } else {
            None
        };

        let inotify_fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if inotify_fd < 0 {
            let err = io::Error::last_os_error();
            unsafe {
                libc::close(wake_read_fd);
                libc::close(wake_write_fd);
                if let Some(pfd) = pidfd {
                    libc::close(pfd);
                }
            }
            return Err(err);
        }

        if let Some(ref bin) = binary {
            if let Some(parent_dir) = bin.path.parent() {
                if let Ok(c_dir) = CString::new(parent_dir.as_os_str().as_bytes()) {
                    let mask = libc::IN_MOVED_TO
                        | libc::IN_CREATE
                        | libc::IN_DELETE
                        | libc::IN_DELETE_SELF
                        | libc::IN_MOVE_SELF;
                    unsafe {
                        libc::inotify_add_watch(inotify_fd, c_dir.as_ptr(), mask);
                    }
                }
            }
            if let Ok(c_bin) = CString::new(bin.path.as_os_str().as_bytes()) {
                let mask = libc::IN_DELETE_SELF
                    | libc::IN_MOVE_SELF
                    | libc::IN_ATTRIB
                    | libc::IN_CLOSE_WRITE
                    | libc::IN_MODIFY;
                unsafe {
                    libc::inotify_add_watch(inotify_fd, c_bin.as_ptr(), mask);
                }
            }
        }

        Ok(Self {
            stdin_fd,
            wake_read_fd,
            wake_write_fd,
            pidfd,
            inotify_fd,
            binary,
            parent_exited_early,
        })
    }

    fn wake_write_fd(&self) -> i32 {
        self.wake_write_fd
    }

    fn wait(&self) -> io::Result<OsWaitEvent> {
        if self.parent_exited_early {
            return Ok(OsWaitEvent::ParentGone);
        }
        loop {
            let mut fds = Vec::with_capacity(4);
            fds.push(libc::pollfd {
                fd: self.stdin_fd,
                events: libc::POLLIN,
                revents: 0,
            });
            fds.push(libc::pollfd {
                fd: self.wake_read_fd,
                events: libc::POLLIN,
                revents: 0,
            });
            fds.push(libc::pollfd {
                fd: self.inotify_fd,
                events: libc::POLLIN,
                revents: 0,
            });
            if let Some(pfd) = self.pidfd {
                fds.push(libc::pollfd {
                    fd: pfd,
                    events: libc::POLLIN,
                    revents: 0,
                });
            }

            // Infinite timeout (-1): zero periodic timer wakeups while idle.
            let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) };
            if rc < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }

            if fds[1].revents != 0 {
                let mut sink = [0u8; 64];
                while unsafe { libc::read(self.wake_read_fd, sink.as_mut_ptr().cast(), sink.len()) }
                    > 0
                {}
                return Ok(OsWaitEvent::WakePipe);
            }
            if self.pidfd.is_some() && fds[3].revents != 0 {
                return Ok(OsWaitEvent::ParentGone);
            }
            if fds[2].revents != 0 {
                let mut sink = [0u8; 4096];
                while unsafe { libc::read(self.inotify_fd, sink.as_mut_ptr().cast(), sink.len()) }
                    > 0
                {}
                if self
                    .binary
                    .as_ref()
                    .is_some_and(BinaryIdentity::changed_on_disk)
                {
                    return Ok(OsWaitEvent::BinaryReplaced);
                }
                // Unrelated file event in the same directory; keep waiting if
                // stdin is not readable.
                if fds[0].revents == 0 {
                    continue;
                }
            }
            if fds[0].revents != 0 {
                return Ok(OsWaitEvent::StdinReady);
            }
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for OsEventWaiter {
    fn drop(&mut self) {
        unsafe {
            libc::close(self.wake_read_fd);
            libc::close(self.wake_write_fd);
            if let Some(pfd) = self.pidfd {
                libc::close(pfd);
            }
            libc::close(self.inotify_fd);
        }
    }
}

#[cfg(target_os = "macos")]
struct OsEventWaiter {
    kq: i32,
    stdin_fd: i32,
    wake_read_fd: i32,
    wake_write_fd: i32,
    binary_fd: Option<i32>,
    parent_dir_fd: Option<i32>,
    binary: Option<BinaryIdentity>,
    parent_exited_early: bool,
}

#[cfg(target_os = "macos")]
impl OsEventWaiter {
    fn new(stdin_fd: i32, parent_pid: i32, binary: Option<BinaryIdentity>) -> io::Result<Self> {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        let mut pipe_fds = [-1i32; 2];
        if unsafe { libc::pipe(pipe_fds.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let wake_read_fd = pipe_fds[0];
        let wake_write_fd = pipe_fds[1];
        for fd in [wake_read_fd, wake_write_fd] {
            unsafe {
                let flags = libc::fcntl(fd, libc::F_GETFL);
                if flags >= 0 {
                    libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
                }
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
        }

        let kq = unsafe { libc::kqueue() };
        if kq < 0 {
            let err = io::Error::last_os_error();
            unsafe {
                libc::close(wake_read_fd);
                libc::close(wake_write_fd);
            }
            return Err(err);
        }
        unsafe {
            libc::fcntl(kq, libc::F_SETFD, libc::FD_CLOEXEC);
        }

        let mut binary_fd = None;
        let mut parent_dir_fd = None;
        if let Some(ref bin) = binary {
            if let Ok(c_bin) = CString::new(bin.path.as_os_str().as_bytes()) {
                let fd = unsafe { libc::open(c_bin.as_ptr(), libc::O_EVTONLY | libc::O_CLOEXEC) };
                if fd >= 0 {
                    binary_fd = Some(fd);
                }
            }
            if let Some(dir) = bin.path.parent() {
                if let Ok(c_dir) = CString::new(dir.as_os_str().as_bytes()) {
                    let fd =
                        unsafe { libc::open(c_dir.as_ptr(), libc::O_EVTONLY | libc::O_CLOEXEC) };
                    if fd >= 0 {
                        parent_dir_fd = Some(fd);
                    }
                }
            }
        }

        let mut changes = Vec::with_capacity(5);
        changes.push(libc::kevent {
            ident: stdin_fd as libc::uintptr_t,
            filter: libc::EVFILT_READ,
            flags: libc::EV_ADD,
            fflags: 0,
            data: 0,
            udata: std::ptr::null_mut(),
        });
        changes.push(libc::kevent {
            ident: wake_read_fd as libc::uintptr_t,
            filter: libc::EVFILT_READ,
            flags: libc::EV_ADD | libc::EV_CLEAR,
            fflags: 0,
            data: 0,
            udata: std::ptr::null_mut(),
        });
        if let Some(fd) = binary_fd {
            changes.push(libc::kevent {
                ident: fd as libc::uintptr_t,
                filter: libc::EVFILT_VNODE,
                flags: libc::EV_ADD | libc::EV_CLEAR,
                fflags: libc::NOTE_DELETE
                    | libc::NOTE_WRITE
                    | libc::NOTE_RENAME
                    | libc::NOTE_REVOKE
                    | libc::NOTE_ATTRIB,
                data: 0,
                udata: std::ptr::null_mut(),
            });
        }
        if let Some(fd) = parent_dir_fd {
            changes.push(libc::kevent {
                ident: fd as libc::uintptr_t,
                filter: libc::EVFILT_VNODE,
                flags: libc::EV_ADD | libc::EV_CLEAR,
                fflags: libc::NOTE_WRITE | libc::NOTE_RENAME | libc::NOTE_DELETE,
                data: 0,
                udata: std::ptr::null_mut(),
            });
        }

        let reg_rc = unsafe {
            libc::kevent(
                kq,
                changes.as_ptr(),
                changes.len() as i32,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            )
        };
        if reg_rc < 0 {
            let err = io::Error::last_os_error();
            unsafe {
                libc::close(kq);
                libc::close(wake_read_fd);
                libc::close(wake_write_fd);
                if let Some(fd) = binary_fd {
                    libc::close(fd);
                }
                if let Some(fd) = parent_dir_fd {
                    libc::close(fd);
                }
            }
            return Err(err);
        }

        let mut parent_exited_early = false;
        if parent_pid > 1 {
            let proc_ev = libc::kevent {
                ident: parent_pid as libc::uintptr_t,
                filter: libc::EVFILT_PROC,
                flags: libc::EV_ADD | libc::EV_ONESHOT,
                fflags: libc::NOTE_EXIT,
                data: 0,
                udata: std::ptr::null_mut(),
            };
            let rc =
                unsafe { libc::kevent(kq, &proc_ev, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
            if rc < 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::ESRCH) {
                    parent_exited_early = true;
                } else {
                    unsafe {
                        libc::close(kq);
                        libc::close(wake_read_fd);
                        libc::close(wake_write_fd);
                        if let Some(fd) = binary_fd {
                            libc::close(fd);
                        }
                        if let Some(fd) = parent_dir_fd {
                            libc::close(fd);
                        }
                    }
                    return Err(err);
                }
            }
        }

        Ok(Self {
            kq,
            stdin_fd,
            wake_read_fd,
            wake_write_fd,
            binary_fd,
            parent_dir_fd,
            binary,
            parent_exited_early,
        })
    }

    fn wake_write_fd(&self) -> i32 {
        self.wake_write_fd
    }

    fn wait(&self) -> io::Result<OsWaitEvent> {
        if self.parent_exited_early {
            return Ok(OsWaitEvent::ParentGone);
        }
        let mut events: [libc::kevent; 8] = unsafe { std::mem::zeroed() };
        loop {
            // NULL timeout: infinite kernel wait = zero periodic timer wakeups.
            let n = unsafe {
                libc::kevent(
                    self.kq,
                    std::ptr::null(),
                    0,
                    events.as_mut_ptr(),
                    events.len() as i32,
                    std::ptr::null(),
                )
            };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            let mut stdin_ready = false;
            for ev in &events[..n as usize] {
                if ev.filter == libc::EVFILT_READ && ev.ident == self.wake_read_fd as usize {
                    let mut sink = [0u8; 64];
                    while unsafe {
                        libc::read(self.wake_read_fd, sink.as_mut_ptr().cast(), sink.len())
                    } > 0
                    {}
                    return Ok(OsWaitEvent::WakePipe);
                }
                if ev.filter == libc::EVFILT_PROC {
                    return Ok(OsWaitEvent::ParentGone);
                }
                if ev.filter == libc::EVFILT_VNODE
                    && self
                        .binary
                        .as_ref()
                        .is_some_and(BinaryIdentity::changed_on_disk)
                {
                    return Ok(OsWaitEvent::BinaryReplaced);
                }
                if ev.filter == libc::EVFILT_READ && ev.ident == self.stdin_fd as usize {
                    stdin_ready = true;
                }
            }
            if stdin_ready {
                return Ok(OsWaitEvent::StdinReady);
            }
        }
    }
}

#[cfg(target_os = "macos")]
impl Drop for OsEventWaiter {
    fn drop(&mut self) {
        unsafe {
            libc::close(self.kq);
            libc::close(self.wake_read_fd);
            libc::close(self.wake_write_fd);
            if let Some(fd) = self.binary_fd {
                libc::close(fd);
            }
            if let Some(fd) = self.parent_dir_fd {
                libc::close(fd);
            }
        }
    }
}

/// OS-native multiplexed input reader for Linux (`pidfd_open` + `inotify` +
/// `poll`) and macOS (`kqueue` `EVFILT_PROC` + `EVFILT_VNODE`). Produces zero
/// periodic timer wakeups while idle.
#[cfg(any(target_os = "linux", target_os = "macos"))]
struct OsHostInput {
    waiter: OsEventWaiter,
    stdin_fd: i32,
    wire: Arc<Wire>,
    lifecycle: LifecycleGuard,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl OsHostInput {
    fn new(wire: Arc<Wire>, lifecycle: LifecycleGuard) -> io::Result<Self> {
        let parent_pid = unsafe { libc::getppid() };
        let binary = BinaryIdentity::current();
        Self::from_parts(libc::STDIN_FILENO, parent_pid, binary, wire, lifecycle)
    }

    fn from_parts(
        stdin_fd: i32,
        parent_pid: i32,
        binary: Option<BinaryIdentity>,
        wire: Arc<Wire>,
        lifecycle: LifecycleGuard,
    ) -> io::Result<Self> {
        let waiter = OsEventWaiter::new(stdin_fd, parent_pid, binary)?;
        wire.input_wake_fd
            .store(waiter.wake_write_fd(), Ordering::Release);
        // Close the registration race: if the parent died or the binary was
        // replaced before the watcher registered, `lifecycle.check_now()`
        // catches it on the first `read_loop` boundary.
        Ok(Self {
            waiter,
            stdin_fd,
            wire,
            lifecycle,
        })
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Drop for OsHostInput {
    fn drop(&mut self) {
        self.wire.input_wake_fd.store(-1, Ordering::Release);
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Read for OsHostInput {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        loop {
            if self.wire.broken.load(Ordering::Relaxed) {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "stdout unavailable; input cancelled",
                ));
            }
            match self.waiter.wait()? {
                OsWaitEvent::WakePipe => {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "stdout unavailable; input cancelled",
                    ));
                }
                OsWaitEvent::ParentGone => {
                    if self.lifecycle.at_frame_boundary.load(Ordering::Acquire) {
                        self.lifecycle.note_retire(&Stop::ParentGone);
                        return Err(io::Error::new(
                            io::ErrorKind::ConnectionAborted,
                            "server retiring cleanly",
                        ));
                    }
                }
                OsWaitEvent::BinaryReplaced => {
                    if self.lifecycle.at_frame_boundary.load(Ordering::Acquire) {
                        self.lifecycle.note_retire(&Stop::BinaryReplaced);
                        return Err(io::Error::new(
                            io::ErrorKind::ConnectionAborted,
                            "server retiring cleanly",
                        ));
                    }
                }
                OsWaitEvent::StdinReady => {
                    let rc = unsafe {
                        libc::read(self.stdin_fd, bytes.as_mut_ptr().cast(), bytes.len())
                    };
                    if rc < 0 {
                        let err = io::Error::last_os_error();
                        if err.kind() == io::ErrorKind::Interrupted {
                            continue;
                        }
                        return Err(err);
                    }
                    let count = rc as usize;
                    if count > 0 {
                        self.lifecycle
                            .at_frame_boundary
                            .store(false, Ordering::Release);
                    }
                    return Ok(count);
                }
            }
        }
    }
}

enum LiveInput {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    Os(OsHostInput),
    Fallback(HostInput),
}

impl LiveInput {
    fn new(wire: Arc<Wire>, lifecycle: LifecycleGuard) -> io::Result<Self> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            match OsHostInput::new(Arc::clone(&wire), lifecycle.clone()) {
                Ok(os) => return Ok(Self::Os(os)),
                Err(err) => {
                    log::debug!(
                        target: "mcp",
                        "OS-native event multiplexer unavailable ({err}); falling back to timer poll"
                    );
                }
            }
        }
        Ok(Self::Fallback(HostInput::new(wire, lifecycle)?))
    }
}

impl Read for LiveInput {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        match self {
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            Self::Os(os) => os.read(bytes),
            Self::Fallback(fb) => fb.read(bytes),
        }
    }
}

fn serve(wire: Arc<Wire>) -> Stop {
    let mut era = Era::Unknown;
    let budget = call_budget();
    let watchlist = Arc::new(Watchlist::default());
    let in_flight = Arc::new(AtomicUsize::new(0));
    let lifecycle = LifecycleGuard::live();
    let pool = WorkerPool::new(MAX_IN_FLIGHT, WORKER_IDLE_TIMEOUT);
    spawn_watchdog(Arc::clone(&watchlist), Arc::clone(&wire));

    let input = match LiveInput::new(Arc::clone(&wire), lifecycle.clone()) {
        Ok(input) => input,
        Err(error) => return Stop::StreamFault(format!("stdin worker could not start: {error}")),
    };
    let mut reader = BufReader::new(input);

    let stop = read_loop_with_pool(
        &mut reader,
        &wire,
        &mut era,
        &watchlist,
        &in_flight,
        budget,
        &lifecycle,
        &pool,
    );
    if wire.broken.load(Ordering::Relaxed) {
        pool.shutdown();
        return Stop::ClientGone;
    }
    // Closing stdin (or retiring cleanly) means "no more requests", not
    // "discard the ones you took". Exiting straight away killed every worker
    // mid-flight, so a client that pipelined a request and closed the pipe
    // never got its answer — which the stress suite caught as fourteen missing
    // responses.
    drain_in_flight(&in_flight, budget);
    pool.shutdown();
    stop
}

/// Wait for `in_flight` to fall below the ceiling. False if it never did.
fn wait_for_slot(in_flight: &AtomicUsize, budget: Duration) -> bool {
    let deadline = Instant::now() + budget;
    loop {
        let current = in_flight.load(Ordering::Acquire);
        if current < MAX_IN_FLIGHT
            && in_flight
                .compare_exchange(current, current + 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(SLOT_POLL);
    }
}

/// Give accepted requests a bounded chance to finish before the process exits.
///
/// The grace is the call budget plus [`DRAIN_GRACE`], because a request that has already
/// outlived its budget was answered by the watchdog and its worker is only
/// still running to release its slot.
fn drain_in_flight(in_flight: &AtomicUsize, budget: Duration) {
    let deadline = Instant::now() + budget + DRAIN_GRACE;
    while in_flight.load(Ordering::Acquire) > 0 && Instant::now() < deadline {
        std::thread::sleep(SLOT_POLL);
    }
}

#[cfg(test)]
fn read_loop<R: std::io::BufRead>(
    reader: &mut R,
    wire: &Arc<Wire>,
    era: &mut Era,
    watchlist: &Arc<Watchlist>,
    in_flight: &Arc<AtomicUsize>,
    budget: Duration,
    lifecycle: &LifecycleGuard,
) -> Stop {
    let pool = WorkerPool::new(MAX_IN_FLIGHT, WORKER_IDLE_TIMEOUT);
    let stop = read_loop_with_pool(
        reader, wire, era, watchlist, in_flight, budget, lifecycle, &pool,
    );
    drain_in_flight(in_flight, budget);
    pool.shutdown();
    stop
}

#[allow(clippy::too_many_arguments)]
fn read_loop_with_pool<R: std::io::BufRead>(
    reader: &mut R,
    wire: &Arc<Wire>,
    era: &mut Era,
    watchlist: &Arc<Watchlist>,
    in_flight: &Arc<AtomicUsize>,
    budget: Duration,
    lifecycle: &LifecycleGuard,
    pool: &WorkerPool,
) -> Stop {
    loop {
        if let Some(stop) = lifecycle.check_now() {
            return stop;
        }
        lifecycle.at_frame_boundary.store(true, Ordering::Release);
        let line = match ndjson::read_frame(reader, MAX_FRAME_BYTES) {
            Ok(Some(line)) => line,
            Ok(None) => return Stop::EndOfInput,
            // A frame too long or not UTF-8 is one bad message, not a dead
            // stream: answer it and read the next one.
            Err(error) if error.is_recoverable() => {
                let response = mcp::err(
                    Value::Null,
                    -32700,
                    format!("Parse error: {}", error.message()),
                    None,
                );
                if !wire.send(&response) {
                    return Stop::ClientGone;
                }
                continue;
            }
            Err(error) => {
                if let Some(stop) = lifecycle.take_retire() {
                    return stop;
                }
                return Stop::StreamFault(error.message());
            }
        };

        if line.trim().is_empty() {
            continue;
        }

        let request: JsonRpcRequest = match serde_json::from_str(&line) {
            Ok(request) => request,
            Err(_) => {
                match malformed(&line) {
                    Some(response) if !wire.send(&response) => return Stop::ClientGone,
                    _ => {}
                }
                continue;
            }
        };

        match mcp::accept(request, era) {
            Accepted::Silent => {}
            Accepted::Answered(response) => {
                if !wire.send(&response) {
                    return Stop::ClientGone;
                }
            }
            Accepted::Ready(ready) => {
                // Fast metadata calls (`ping`, `tools/list`) execute inline
                // without consuming a worker thread or watchlist slot.
                if is_inline_method(&ready) {
                    let panicked = ready.panicked();
                    let response =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| mcp::run(ready)))
                            .unwrap_or(panicked);
                    if !wire.send(&response) {
                        return Stop::ClientGone;
                    }
                    continue;
                }
                // At capacity, wait for a slot rather than refusing outright:
                // a client pipelining a burst of cheap reads is doing nothing
                // wrong, and blocking here is ordinary flow control — its
                // writes back up, which is what a full pipe is for. The wait is
                // bounded so a genuinely wedged server still answers.
                if !wait_for_slot(in_flight, budget) {
                    let response = mcp::err(
                        ready.id().clone(),
                        -32603,
                        format!(
                            "server has been at its {MAX_IN_FLIGHT} concurrent request ceiling \
                             for {} ms; retry",
                            budget.as_millis()
                        ),
                        Some(json!({ "method": ready.method(), "maxInFlight": MAX_IN_FLIGHT })),
                    );
                    if !wire.send(&response) {
                        return Stop::ClientGone;
                    }
                    continue;
                }
                dispatch(
                    pool,
                    ready,
                    Arc::clone(wire),
                    Arc::clone(watchlist),
                    Arc::clone(in_flight),
                    budget,
                );
                // Workers write their own answers, so the main loop would never
                // see a broken pipe on its own. Without this check a server
                // whose client has gone keeps reading and dispatching forever.
                if wire.broken.load(Ordering::Relaxed) {
                    return Stop::ClientGone;
                }
            }
        }
    }
}

/// The help text with `{TRUST_FORMS}` and `{TRUST_PARAGRAPH}` left for [`usage`]
/// to fill: what `trust` is differs by who reads it.
const USAGE_TEMPLATE: &str = "\
waylode-mcp — Waylode MCP server

USAGE:
    waylode-mcp
    waylode-mcp tools [--json]
    waylode-mcp describe <tool>
    waylode-mcp call <tool> [key=value ...] [--json <object|-|@file>] [--write]
                     [--compact] [--timeout-ms N]
    waylode-mcp read <uri> [--compact] [--timeout-ms N]
{TRUST_FORMS}

With no arguments it speaks JSON-RPC (MCP) over stdin and stdout until stdin
closes. An MCP host starts it that way; see `npm run mcp:install`.

The other forms answer one request and exit, for an agent whose MCP connection
is not loaded or has dropped. They run the same tools, argument checks, trust
gates and policy as the server, in this process: `tools` lists the catalog,
`describe` prints one tool's schema, `call` runs one tool and prints its
JSON result on stdout, and `read` prints one waylode:// resource
(waylode://server/manifest lists the rest). They do not get past load: a read
deferred under load is deferred here too.

    waylode-mcp call waylode_insights repo_path=/abs/repo
    waylode-mcp call waylode_list_tasks repo_path=/abs/repo limit=20
    echo '{\"repo_path\":\"/abs/repo\",\"title\":\"...\"}' | waylode-mcp call waylode_add_task --json - --write
    waylode-mcp read waylode://server/manifest

{TRUST_PARAGRAPH}

A key=value is typed by the tool's schema: a string property takes the text as
it is, any other type takes JSON (limit=20, include=true, paths='[\"a\"]').
--json takes a whole argument object inline, from stdin (-) or a file (@path);
a key given twice, in either form, is refused. A tool that changes state (its
readOnlyHint is false) runs only with --write.

EXIT STATUS (call, read):
    0  the tool answered and no part of the answer says it is incomplete
       (still read each facet: this checks the flags below, nothing more)
    1  the tool reported an error, including an argument it refused, or it
       panicked
    2  the command line was wrong: unknown command, tool, option, key or
       resource, or a write without --write
    3  the answer says it is incomplete: ok: false, <facet>_ok: false,
       available: false, a non-empty error string, deferred: true,
       truncated: true, deadline_expired: true or a walk_incomplete reason
       on any object in it (including objects inside lists, where a row's
       own ok: false, available: false or error is data and is not read), the
       result budget cut it, or a resource was cut at its size
       cap. A component that reports itself unavailable (health's
       harness) counts too. The partial result is still printed; stderr names where
       (worktrees.ok, agents.live.ok, items[2].truncated, ...)
    4  no answer within --timeout-ms, which also bounds reading --json from
       stdin or a file (default: WAYLODE_MCP_CALL_TIMEOUT_MS, 60000, for a
       read; 600000 for a write, which stopping midway would leave half
       done). The tool is stopped and its git children taken
       down; nothing is printed on stdout, and a write's outcome is unknown:
       read the state back before retrying

Stdout carries only the answer; warnings go to stderr. A terminal tool
(waylode_terminal_*) acts for the Waylode terminal it runs in
(WAYLODE_TERMINAL_SESSION). Outside one, each call is a new caller
(mcp-<pid>) that cannot reach a child an earlier call left open, so only a
self-contained call (exec with keep_open=false, open_file) is useful there.

OPTIONS:
    -h, --help       Print this message
    -V, --version    Print the version

ENVIRONMENT:
    WAYLODE_MCP_CALL_TIMEOUT_MS       Per-request deadline in ms (default 60000,
                                      at most 600000; zero or junk = default),
                                      and the default --timeout-ms of call/read
    WAYLODE_MCP_WRITE_TIMEOUT_MS      How long a response may take to leave the
                                      process before the client is judged stalled
                                      and the session ends (default 10000). The
                                      read loop and deadline watchdog can wait
                                      this long behind a stalled write. At most
                                      600000 (ten minutes); zero or junk = default.
    WAYLODE_MCP_MAX_RESPONSE_BYTES    Test/diagnostic knob: lowers the response
                                      cap below the 4 MiB frame; never raises it.
    WAYLODE_MCP_EXPOSE_LEGACY=1       Include deprecated gitpulse_* aliases in
                                      tools/list and prompts/list.
    WAYLODE_MCP_NO_DEVMAP=1           Suppress the 11 embedded devmap_* tools
                                      when standalone `devmap mcp` is loaded
                                      (legacy fallback: GITPULSE_MCP_NO_DEVMAP).
";

const TRUST_FORMS_PERSON: &str =
    "    waylode-mcp trust <path> | --yes <path> | --folder <dir> | --list | --revoke <path>";
/// An agent's help names the forms it may run only: the grant forms refuse
/// under an agent marker, and no text it reads names the flag that skips the
/// terminal.
const TRUST_FORMS_AGENT: &str = "    waylode-mcp trust --list | --revoke <path>";

const TRUST_PARAGRAPH_PERSON: &str = "\
`trust` grants a repository the trust that running code in it requires (Git and
the read tools already work in a repository whose own Git setup runs nothing),
on a host with no Waylode desktop (a Linux cloud or SSH machine); it exists only
in this headless build. It is for the person who owns the host, in a terminal:
it shows the repository and asks them to type its folder name, and it refuses
without a terminal on stdin and stderr, and inside an agent session.
`trust --folder <dir>` trusts every repository inside <dir>, including ones
added later (not the home folder or what contains it, temporary or shared
folders, or a folder another account can write). `trust --yes <path>` skips the
terminal for a setup script and records the grant as scripted; it is refused
inside an agent session like every other form. `trust --list` shows each grant,
trusted folder and \"always ask\", when it was recorded and by which surface;
`trust --revoke <path>` removes one and makes it always ask. The desktop build grants in the Waylode app instead, and
its `trust` says so and exits 1. This server never grants trust itself.";

const TRUST_PARAGRAPH_AGENT: &str = "\
`trust` exists only in the headless build, for a host with no Waylode desktop (a
Linux cloud or SSH machine). Granting a repository the trust that running code
in it requires is the person's step: the person who owns the host runs it in
their own terminal, where it asks them to type the repository's folder name. It
refuses inside an agent session, so do not run it; ask that person.
`trust --list` shows each grant, trusted folder and \"always ask\", when it was
recorded and by which surface; `trust --revoke <path>` removes one and makes it
always ask. The desktop build grants in the Waylode app instead, and its `trust`
says so and exits 1. This server never grants trust itself.";

/// The help text for `agent` (whether this process runs under an agent marker).
fn usage(agent: bool) -> String {
    let (forms, paragraph) = if agent {
        (TRUST_FORMS_AGENT, TRUST_PARAGRAPH_AGENT)
    } else {
        (TRUST_FORMS_PERSON, TRUST_PARAGRAPH_PERSON)
    };
    USAGE_TEMPLATE
        .replace("{TRUST_FORMS}", forms)
        .replace("{TRUST_PARAGRAPH}", paragraph)
}

/// What the command line asked for. Hosts pass no arguments, so any argument
/// is a person at a terminal, and serving them would wait on a stdin nobody
/// writes to — a `waylode-mcp --help` that never returns.
#[derive(Debug, PartialEq, Eq)]
enum Invocation {
    Serve,
    Help,
    Version,
    /// A one-shot command ([`CLI_COMMANDS`]), with its whole argument list.
    Command(Vec<String>),
    Unknown(String),
}

fn invocation(args: &[String]) -> Invocation {
    match args {
        [] => Invocation::Serve,
        [only] if only == "--help" || only == "-h" => Invocation::Help,
        [only] if only == "--version" || only == "-V" => Invocation::Version,
        [first, ..] if CLI_COMMANDS.contains(&first.as_str()) => Invocation::Command(args.to_vec()),
        _ => Invocation::Unknown(args.join(" ")),
    }
}

/// `--version`: the version line, unchanged for whatever reads it, then the
/// one-shot commands this build answers. `mcp:doctor` reads the second line:
/// the version does not move between releases, so it is the only way to tell
/// an installed binary that predates a command the skills tell agents to run.
fn version_text() -> String {
    format!(
        "{} {}\ncommands: {}\n",
        mcp::SERVER_NAME,
        mcp::server_version(),
        CLI_COMMANDS.join(", ")
    )
}

/// The command line as text, or the 1-based position and bytes of the first argument that is
/// not Unicode. Repositories are named by string end to end (the trust store, the tools'
/// `repo_path`), so a path that is not valid UTF-8 is unsupported and refused as a usage
/// error; nothing is granted or run.
fn utf8_arguments(
    raw: impl Iterator<Item = std::ffi::OsString>,
) -> Result<Vec<String>, (usize, std::ffi::OsString)> {
    raw.enumerate()
        .map(|(index, arg)| arg.into_string().map_err(|arg| (index + 1, arg)))
        .collect()
}

/// Answers a command line that is not a host's. Returns `None` to serve, or
/// the arguments of a one-shot command for [`run_command`], which runs only
/// after the process is set up as the server would be: logging, descriptor
/// headroom and the signal handlers that take a tool's `git` children down
/// with it when the caller's own timeout kills this process.
fn answer_command_line() -> Option<Vec<String>> {
    use std::io::Write;
    // Not `std::env::args()`, which panics on a non-Unicode argument (a Latin-1 directory
    // name on a Linux host) with status 101, outside the documented exit codes.
    let args = match utf8_arguments(std::env::args_os().skip(1)) {
        Ok(args) => args,
        Err((position, raw)) => {
            eprintln!(
                "waylode-mcp: argument {position} is not valid UTF-8: {:?} (see --help)",
                raw.to_string_lossy()
            );
            std::process::exit(2);
        }
    };
    let text = match invocation(&args) {
        Invocation::Serve => return None,
        Invocation::Command(args) => return Some(args),
        Invocation::Help => usage(waylode_lib::agent_env::running_under_current().is_some()),
        Invocation::Version => version_text(),
        Invocation::Unknown(given) => {
            eprintln!(
                "waylode-mcp: unexpected argument {given:?}; a host passes none (see --help)"
            );
            std::process::exit(2);
        }
    };
    let mut out = io::stdout().lock();
    let written = out.write_all(text.as_bytes()).and_then(|()| out.flush());
    std::process::exit(if written.is_ok() { 0 } else { 1 });
}

fn main() {
    // Agent and scheduled work: shed before the app the user is looking at is
    // deferred, on every thread this process starts. First, so no thread has
    // already been given the app's default.
    waylode_lib::engine::process::run_process_as_background();
    // A caller (an agent) is blocked on every read this server answers, so its
    // background spawns wait out a low budget, bounded, rather than being shed
    // at 0.000s. Still above the reserve: see the function's doc comment for
    // why this is not Reactive.
    waylode_lib::engine::process::run_process_awaiting_background_budget();
    // And from the per-user spawn budget every GitPulse process shares, before
    // any spawn builds the gate.
    waylode_lib::engine::process::run_process_with_shared_spawn_budget();
    // Both switches above only set a flag. Everything below logs, spawns or
    // arms a handler, and none of it applies to printing a usage line.
    let command = answer_command_line();
    waylode_lib::logging::init();
    if command.is_some() {
        // A one-shot caller reads stderr beside the answer, and the setup
        // narration below is for a long-lived server's log. Warnings and
        // errors still reach both the log file and stderr.
        log::set_max_level(log::LevelFilter::Warn);
    }
    waylode_lib::logging::install_panic_hook();
    // Same descriptor headroom the GUI takes: this server answers agent
    // traffic through the same git engine, and a launchd-inherited limit
    // of 256 fails its spawns exactly the same way.
    log::info!(target: "setup", "{}", waylode_lib::limits::raise_open_file_limit().describe());
    // An agent host that stops this server sends SIGTERM. Without a handler
    // the default action ends the process instantly and every `git` a tool
    // call had in flight keeps running against the user's repository, holding
    // `.git/index.lock`, attributed to a server that no longer exists.
    // Reported either way, so a guarantee that could not be armed is in the
    // log rather than assumed.
    let signals = waylode_lib::procguard::install_signal_handlers();
    signals.log_setup();
    waylode_lib::procguard::containment().log_setup();

    if let Some(args) = command {
        exit_reaping(run_one_shot(&args));
    }

    let wire = Arc::new(Wire::new());
    let code = match serve(Arc::clone(&wire)) {
        Stop::EndOfInput => {
            log::info!(target: "mcp", "stdin closed; exiting");
            0
        }
        Stop::ClientGone => {
            log::warn!(target: "mcp", "stdout is closed; the client went away");
            0
        }
        Stop::BinaryReplaced => {
            log::info!(target: "mcp", "waylode-mcp binary changed on disk; retiring cleanly");
            0
        }
        Stop::ParentGone => {
            log::info!(target: "mcp", "parent process exited; retiring cleanly");
            0
        }
        Stop::StreamFault(why) => {
            log::error!(target: "mcp", "stdin failed: {why}");
            1
        }
    };
    // Exit without waiting on abandoned workers. They hold no lock the client
    // can observe, and blocking here would let one wedged git subprocess turn
    // the documented "close stdin and wait" shutdown into a forced kill.
    exit_reaping(code);
}

/// Ends the process with `code` after taking down any child still registered.
///
/// Not waiting on a worker is not the same as leaving its subprocess
/// running, and `process::exit` runs no destructor that would tell the
/// difference. So the children themselves are taken down first: this returns
/// immediately when none are registered, and otherwise costs one
/// `procguard::CHILD_GRACE` — the window in which `git` removes its own
/// `.git/index.lock` instead of leaving it for the user to find.
fn exit_reaping(code: i32) -> ! {
    let sweep = waylode_lib::procguard::reap_all(waylode_lib::procguard::CHILD_GRACE);
    if sweep.is_complete() {
        log::info!(target: "shutdown", "{}", sweep.describe());
    } else {
        log::warn!(target: "shutdown", "{}", sweep.describe());
    }
    waylode_lib::procguard::exit(code);
}

// ---------------------------------------------------------------------------
// One-shot commands: `tools`, `describe`, `call`, `read` ([`CLI_COMMANDS`]).
//
// An agent whose MCP connection is not loaded, was dropped by its host, or is
// wedged still has a shell. These answer one request from it and exit. They
// add no tool and no rule of their own: `call` and `read` hand a
// `tools/call` or `resources/read` request to [`mcp::accept`] and
// [`mcp::run`], the pair the server uses, so argument validation, the result
// budget, unknown-tool handling, repository trust and policy gates are the
// server's own, in this process.
// ---------------------------------------------------------------------------

/// The first arguments that select a one-shot command instead of serving.
const CLI_COMMANDS: [&str; 5] = ["tools", "describe", "call", "read", "trust"];

/// Exit statuses of the one-shot commands. Distinct, so a caller chaining
/// `&&` never reads "could not look" as "looked and found nothing".
mod exit_status {
    /// The tool answered completely.
    pub const OK: i32 = 0;
    /// The tool reported an error, including an argument it refused.
    pub const TOOL_ERROR: i32 = 1;
    /// The command line was wrong: unknown command, tool, option or key.
    pub const USAGE: i32 = 2;
    /// The tool answered and said the answer is incomplete, on any object in
    /// it, lists included (`incomplete_parts`), or a resource was cut at its
    /// size cap. The partial answer is printed.
    pub const INCOMPLETE: i32 = 3;
    /// No answer within the deadline. The tool was stopped, so a write's
    /// outcome is unknown.
    pub const TIMED_OUT: i32 = 4;
}

#[derive(Debug, PartialEq)]
enum CliCommand {
    Tools {
        json: bool,
    },
    Describe {
        tool: String,
    },
    Call {
        tool: String,
        arguments: Value,
        compact: bool,
        timeout: Duration,
    },
    Read {
        uri: String,
        compact: bool,
        timeout: Duration,
    },
}

/// What a one-shot command prints and how it exits.
#[derive(Debug, PartialEq)]
struct CliOutput {
    code: i32,
    stdout: String,
    stderr: String,
}

impl CliOutput {
    fn usage(message: impl std::fmt::Display) -> Self {
        CliOutput {
            code: exit_status::USAGE,
            stdout: String::new(),
            stderr: format!("waylode-mcp: {message} (see --help)\n"),
        }
    }
}

/// Runs one command and returns its exit status.
///
/// This process exits when the command returns, which ends any background
/// thread and, through `exit_reaping`, any child: a build a tool would start
/// in the background (a worktree's seeded index refresh) must run here
/// instead, so the process declares itself short-lived first.
fn run_one_shot(args: &[String]) -> i32 {
    waylode_lib::devmap::live::run_process_short_lived();
    match args.split_first() {
        Some((command, rest)) if command == "trust" => run_trust(rest),
        _ => run_command(args),
    }
}

/// What `trust` says in the desktop build. Trust there is granted in the app,
/// and a second way to grant is not shipped in it, so this refuses rather than
/// reading as an unknown command.
#[cfg(feature = "gui")]
fn desktop_trust_notice() -> CliOutput {
    desktop_trust_notice_for(cfg!(target_os = "macos"))
}

/// [`desktop_trust_notice`] for a given platform: a Linux or Windows desktop build names
/// "this computer", not "this Mac".
#[cfg(feature = "gui")]
fn desktop_trust_notice_for(is_macos: bool) -> CliOutput {
    let place = if is_macos { "Mac" } else { "computer" };
    CliOutput {
        code: exit_status::TOOL_ERROR,
        stdout: String::new(),
        stderr: format!(
            "waylode-mcp: grant trust in the Waylode app on this {place}: open the repository \
             and choose Trust and Open. `waylode-mcp trust` exists only in the headless Linux \
             build, which has no app to open.\n"
        ),
    }
}

#[cfg(feature = "gui")]
fn run_trust(_args: &[String]) -> i32 {
    let output = desktop_trust_notice();
    eprint!("{}", output.stderr);
    output.code
}

/// `trust` on a host with no desktop: [`waylode_lib::trust_cli`] with this
/// process's own terminals, environment and streams.
#[cfg(not(feature = "gui"))]
fn run_trust(args: &[String]) -> i32 {
    use std::io::IsTerminal;
    use waylode_lib::trust_cli;
    // One-shot commands run at Warn (see `main`), which would drop the one log
    // line each grant and revoke writes; `trust` is the command whose changes
    // are worth keeping a record of.
    log::set_max_level(log::LevelFilter::Info);
    let agent = waylode_lib::agent_env::running_under_current().is_some();
    let command = match trust_cli::parse_for(args, agent) {
        Ok(command) => command,
        Err(message) => {
            eprintln!("{}", trust_cli::usage_failure(&message, agent));
            return trust_cli::exit::USAGE;
        }
    };
    let stdin = io::stdin();
    let stdin_is_terminal = stdin.is_terminal();
    let stderr_is_terminal = io::stderr().is_terminal();
    let mut input = stdin.lock();
    let (mut stdout, mut stderr) = (io::stdout().lock(), io::stderr().lock());
    // Without a usable home folder no folder can be judged, so refuse here,
    // before a prompt, rather than run with the home rule silently absent.
    let places = match waylode_lib::repository_trust::folder::Places::here() {
        Ok(places) => places,
        Err(why) => {
            eprintln!("waylode-mcp: {why}");
            return trust_cli::exit::REFUSED;
        }
    };
    trust_cli::run(
        command,
        &mut trust_cli::Host {
            stdin_is_terminal,
            stderr_is_terminal,
            env: &|name| std::env::var(name).ok(),
            input: &mut input,
            stdout: &mut stdout,
            stderr: &mut stderr,
            places: &places,
        },
    )
}

fn run_command(args: &[String]) -> i32 {
    use std::io::Write;
    let catalog = mcp::tools();
    // A stdin that never closes is a stall, not a usage error: it exits 4 as
    // a tool that never answers does.
    let stalled = std::cell::Cell::new(false);
    let read = |source: &str, within: Duration| match read_argument_source_within(source, within) {
        Ok(text) => Ok(text),
        Err(ReadFailure::Failed(message)) => Err(message),
        Err(ReadFailure::Stalled(message)) => {
            stalled.set(true);
            Err(message)
        }
    };
    let output = match parse_command(args, &catalog, &read) {
        Ok(command) => execute(command, &catalog),
        Err(message) if stalled.get() => CliOutput {
            code: exit_status::TIMED_OUT,
            stdout: String::new(),
            stderr: format!("waylode-mcp: {message}\n"),
        },
        Err(message) => CliOutput::usage(message),
    };
    // Stdout first: it is the answer. A reader that closed it early (`| head`)
    // gets a failing status rather than a silent success.
    let mut stdout = io::stdout().lock();
    let wrote = stdout
        .write_all(output.stdout.as_bytes())
        .and_then(|()| stdout.flush());
    drop(stdout);
    if !output.stderr.is_empty() {
        let mut stderr = io::stderr().lock();
        let _ = stderr.write_all(output.stderr.as_bytes());
    }
    match wrote {
        Ok(()) => output.code,
        Err(error) => {
            eprintln!("waylode-mcp: could not write the result to stdout: {error}");
            exit_status::TOOL_ERROR.max(output.code)
        }
    }
}

/// Reads `--json -` (stdin) or `--json @path`, bounded by the frame a server
/// would accept, so a runaway pipe is refused rather than buffered.
fn read_argument_source(source: &str) -> Result<String, String> {
    let limit = mcp::MAX_FRAME_BYTES;
    let reader: Box<dyn Read> = if source == "-" {
        Box::new(io::stdin())
    } else {
        let path = source.strip_prefix('@').unwrap_or(source);
        Box::new(std::fs::File::open(path).map_err(|e| format!("--json {source}: {e}"))?)
    };
    let mut bytes = Vec::new();
    reader
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("--json {source}: {e}"))?;
    if bytes.len() > limit {
        return Err(format!("--json {source} is larger than {limit} bytes"));
    }
    String::from_utf8(bytes).map_err(|_| format!("--json {source} is not UTF-8"))
}

/// Reads `--json -` or `--json @path` for [`parse_command`]; the second
/// argument is how long it may wait.
type ArgumentReader<'a> = dyn Fn(&str, Duration) -> Result<String, String> + 'a;

/// Why a `--json` source did not come back.
#[derive(Debug)]
enum ReadFailure {
    /// It could not be read, was too large or not UTF-8.
    Failed(String),
    /// It did not finish within the deadline: a stdin nobody closes, a FIFO
    /// nobody writes.
    Stalled(String),
}

/// [`read_argument_source`] under a deadline, so a source that never ends
/// exits 4 like a tool that never answers. The read runs on its own thread
/// (opening a FIFO blocks too); a thread still blocked when the deadline
/// passes is left to the process exit that follows.
fn read_argument_source_within(source: &str, within: Duration) -> Result<String, ReadFailure> {
    let (sender, receiver) = mpsc::sync_channel(1);
    let owned = source.to_owned();
    let spawned = waylode_lib::supervisor::spawn_once(
        "waylode-mcp-argument",
        "mcp one-shot argument read",
        move || {
            let _ = sender.send(read_argument_source(&owned));
        },
    );
    if let Err(error) = spawned {
        return Err(ReadFailure::Failed(format!(
            "--json {source}: could not start a reader thread: {error}"
        )));
    }
    match receiver.recv_timeout(within) {
        Ok(result) => result.map_err(ReadFailure::Failed),
        Err(_) => Err(ReadFailure::Stalled(format!(
            "--json {source} did not end within {} ms (--timeout-ms); nothing was run",
            within.as_millis()
        ))),
    }
}

fn parse_command(
    args: &[String],
    catalog: &[Value],
    read: &ArgumentReader<'_>,
) -> Result<CliCommand, String> {
    let Some((command, rest)) = args.split_first() else {
        return Err("no command given".into());
    };
    match command.as_str() {
        "tools" => match rest {
            [] => Ok(CliCommand::Tools { json: false }),
            [flag] if flag == "--json" => Ok(CliCommand::Tools { json: true }),
            _ => Err(format!(
                "`tools` takes only --json, got {:?}",
                rest.join(" ")
            )),
        },
        "describe" => match rest {
            [tool] => find_tool(catalog, tool).map(|_| CliCommand::Describe { tool: tool.clone() }),
            _ => Err("`describe` takes exactly one tool name".into()),
        },
        "call" => parse_call(rest, catalog, read),
        "read" => parse_read(rest),
        other => Err(format!("unknown command {other:?}")),
    }
}

/// The catalog entry for `name`, reading a legacy `gitpulse_` alias as the
/// listed `waylode_` name, so `--write` is decided by the same annotation.
fn find_tool<'a>(catalog: &'a [Value], name: &str) -> Result<&'a Value, String> {
    let canonical = mcp::canonical_tool_name(name);
    catalog
        .iter()
        .find(|tool| tool["name"] == canonical.as_ref())
        .ok_or_else(|| format!("unknown tool {name:?}; `waylode-mcp tools` lists them"))
}

/// A tool runs without `--write` only when it declares itself read-only.
/// Anything else (`false`, or no annotation at all) is treated as a write.
fn is_read_only(tool: &Value) -> bool {
    tool["annotations"]["readOnlyHint"] == true
}

fn parse_call(
    rest: &[String],
    catalog: &[Value],
    read: &ArgumentReader<'_>,
) -> Result<CliCommand, String> {
    let Some((name, rest)) = rest.split_first() else {
        return Err("`call` needs a tool name: waylode-mcp call <tool> [key=value ...]".into());
    };
    if name.starts_with('-') {
        return Err(format!(
            "`call` needs a tool name before options, got {name:?}"
        ));
    }
    let tool = find_tool(catalog, name)?;
    let mut arguments = serde_json::Map::new();
    let mut write = false;
    let mut compact = false;
    let mut json_source: Option<&String> = None;
    let mut timeout = None;
    let mut rest = rest.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--write" => write = true,
            "--compact" => compact = true,
            "--timeout-ms" => set_timeout(&mut timeout, rest.next())?,
            // Read after the loop: the source is read under the deadline, and
            // `--timeout-ms` may come after it.
            "--json" => {
                if json_source.is_some() {
                    return Err("--json given twice".into());
                }
                json_source = Some(rest.next().ok_or(
                    "--json needs a value: a JSON object, - for stdin, or @path for a file",
                )?);
            }
            flag if flag.starts_with('-') => {
                return Err(format!("unknown option {flag:?} for `call`"));
            }
            pair => {
                let Some((key, raw)) = pair.split_once('=') else {
                    return Err(format!("expected key=value, got {pair:?}"));
                };
                let value = typed_value(tool, key, raw)?;
                insert_once(&mut arguments, key.to_owned(), value)?;
            }
        }
    }
    if !is_read_only(tool) && !write {
        return Err(format!(
            "{name} changes state (it is not marked readOnlyHint); pass --write to run it"
        ));
    }
    let timeout = timeout.unwrap_or_else(|| default_timeout(tool));
    if let Some(source) = json_source {
        let text = if source == "-" || source.starts_with('@') {
            read(source, timeout)?
        } else {
            source.clone()
        };
        let parsed: Value =
            serde_json::from_str(&text).map_err(|e| format!("--json is not JSON: {e}"))?;
        let Value::Object(object) = parsed else {
            return Err("--json must be a JSON object".into());
        };
        for (key, value) in object {
            insert_once(&mut arguments, key, value)?;
        }
    }
    Ok(CliCommand::Call {
        tool: name.clone(),
        arguments: Value::Object(arguments),
        compact,
        timeout,
    })
}

/// A read waits the server's own per-request budget. A write waits the
/// longest window there is: stopping one midway (a worktree half created, a
/// merge half done) is worse than waiting for it, and the server, which
/// answers at its budget, still lets the work finish.
fn default_timeout(tool: &Value) -> Duration {
    if is_read_only(tool) {
        call_budget()
    } else {
        MAX_ENV_WINDOW
    }
}

/// `read <uri> [--compact] [--timeout-ms N]`. The URI is the server's to
/// judge: one it does not address comes back as the caller's error.
fn parse_read(rest: &[String]) -> Result<CliCommand, String> {
    let mut uri = None;
    let mut compact = false;
    let mut timeout = None;
    let mut rest = rest.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--compact" => compact = true,
            "--timeout-ms" => set_timeout(&mut timeout, rest.next())?,
            flag if flag.starts_with('-') => {
                return Err(format!("unknown option {flag:?} for `read`"));
            }
            given if uri.is_none() => uri = Some(given.to_owned()),
            extra => return Err(format!("`read` takes one URI, got another: {extra:?}")),
        }
    }
    Ok(CliCommand::Read {
        uri: uri.ok_or("`read` needs a URI: waylode-mcp read waylode://server/manifest")?,
        compact,
        timeout: timeout.unwrap_or_else(call_budget),
    })
}

/// `--timeout-ms N`: a positive whole number of milliseconds, at most
/// [`MAX_ENV_WINDOW`], given once. Refused rather than clamped, so the
/// deadline a caller asked for is the one that runs.
fn set_timeout(slot: &mut Option<Duration>, raw: Option<&String>) -> Result<(), String> {
    if slot.is_some() {
        return Err("--timeout-ms given twice".into());
    }
    let max = MAX_ENV_WINDOW.as_millis();
    let raw = raw.ok_or("--timeout-ms needs a number of milliseconds")?;
    match raw.parse::<u64>() {
        Ok(ms) if ms > 0 && u128::from(ms) <= max => {
            *slot = Some(Duration::from_millis(ms));
            Ok(())
        }
        _ => Err(format!(
            "--timeout-ms takes a whole number of milliseconds from 1 to {max}, got {raw:?}"
        )),
    }
}

fn insert_once(
    arguments: &mut serde_json::Map<String, Value>,
    key: String,
    value: Value,
) -> Result<(), String> {
    if arguments.contains_key(&key) {
        return Err(format!("argument {key:?} given twice"));
    }
    arguments.insert(key, value);
    Ok(())
}

/// Types a `key=value` by the property's declared schema type: a string
/// property takes the text as it is (so `title=42` is the string "42"), and
/// every other type takes JSON. A key the tool does not declare is refused
/// here, with the keys it does take, rather than left for validation.
fn typed_value(tool: &Value, key: &str, raw: &str) -> Result<Value, String> {
    let properties = &tool["inputSchema"]["properties"];
    let Some(schema) = properties.get(key) else {
        let mut accepted: Vec<&str> = properties
            .as_object()
            .map(|p| p.keys().map(String::as_str).collect())
            .unwrap_or_default();
        accepted.sort_unstable();
        return Err(format!(
            "{} takes no argument {key:?}; it takes: {}",
            tool["name"].as_str().unwrap_or("the tool"),
            accepted.join(", ")
        ));
    };
    match schema["type"].as_str() {
        Some("string") => Ok(Value::String(raw.to_owned())),
        declared => serde_json::from_str(raw).map_err(|_| {
            format!(
                "{key} takes {}; {raw:?} is not JSON (quote strings inside arrays and objects, or use --json)",
                declared.unwrap_or("a JSON value")
            )
        }),
    }
}

fn execute(command: CliCommand, catalog: &[Value]) -> CliOutput {
    match command {
        CliCommand::Tools { json } => CliOutput {
            code: exit_status::OK,
            stdout: if json {
                pretty(&Value::Array(catalog.to_vec()))
            } else {
                tool_lines(catalog)
            },
            stderr: String::new(),
        },
        CliCommand::Describe { tool } => match find_tool(catalog, &tool) {
            Ok(entry) => CliOutput {
                code: exit_status::OK,
                stdout: pretty(entry),
                stderr: String::new(),
            },
            Err(message) => CliOutput::usage(message),
        },
        CliCommand::Call {
            tool,
            arguments,
            compact,
            timeout,
        } => {
            let request = cli_request(
                "tools/call",
                json!({ "name": tool, "arguments": arguments }),
            );
            match run_bounded(request, timeout, mcp::run) {
                Bounded::Answered(response) => call_outcome(&response, compact),
                Bounded::TimedOut => timed_out_outcome(&tool, timeout),
            }
        }
        CliCommand::Read {
            uri,
            compact,
            timeout,
        } => {
            let request = cli_request("resources/read", json!({ "uri": uri }));
            match run_bounded(request, timeout, mcp::run) {
                Bounded::Answered(response) => read_outcome(&response, compact),
                Bounded::TimedOut => timed_out_outcome(&uri, timeout),
            }
        }
    }
}

/// One line per tool: name, `read` or `write`, and the first line of its
/// description.
fn tool_lines(catalog: &[Value]) -> String {
    let width = catalog
        .iter()
        .filter_map(|t| t["name"].as_str())
        .map(str::len)
        .max()
        .unwrap_or(0);
    let mut out = String::new();
    for tool in catalog {
        let name = tool["name"].as_str().unwrap_or("");
        let access = if is_read_only(tool) { "read " } else { "write" };
        let summary = tool["description"]
            .as_str()
            .and_then(|d| d.lines().next())
            .unwrap_or("");
        out.push_str(&format!("{name:<width$}  {access}  {summary}\n"));
    }
    out
}

fn pretty(value: &Value) -> String {
    let mut text = serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string());
    text.push('\n');
    text
}

/// One request for the server's own request path.
///
/// A one-shot command has no session to negotiate. The legacy era serves a
/// request without per-request `_meta`, as it serves a client that sent
/// `initialize`, and answers a tool call with its result as compact JSON text.
fn cli_request(method: &str, params: Value) -> JsonRpcRequest {
    JsonRpcRequest {
        jsonrpc: "2.0".into(),
        id: Some(json!(1)),
        method: method.into(),
        params,
    }
}

/// What [`run_bounded`] got back.
#[derive(Debug)]
enum Bounded {
    /// The server's answer, or the answer for a request that panicked or
    /// could not start.
    Answered(JsonRpcResponse),
    /// Nothing within the budget. The caller exits, which stops the work.
    TimedOut,
}

/// Runs one request as the server does — header checks with [`mcp::accept`],
/// the body on a worker thread under a panic guard — and waits at most
/// `budget` for it. `run` is [`mcp::run`] outside tests.
///
/// Unlike the server, nothing is left running past the budget for long: the
/// command returns, and its process exits through [`exit_reaping`], which takes
/// the tool's `git` children down with it.
fn run_bounded<F>(request: JsonRpcRequest, budget: Duration, run: F) -> Bounded
where
    F: FnOnce(Ready) -> JsonRpcResponse + Send + 'static,
{
    let mut era = Era::Legacy;
    let ready = match mcp::accept(request, &mut era) {
        Accepted::Ready(ready) => ready,
        Accepted::Answered(response) => return Bounded::Answered(response),
        Accepted::Silent => {
            return Bounded::Answered(JsonRpcResponse {
                jsonrpc: "2.0",
                id: json!(1),
                result: None,
                error: Some(json!({ "code": -32603, "message": "the request was not answered" })),
            })
        }
    };
    let panicked = ready.panicked();
    let unstarted = ready.unstarted();
    let (sender, receiver) = mpsc::sync_channel(1);
    let worker_panicked = panicked.clone();
    let spawned =
        waylode_lib::supervisor::spawn_once("waylode-mcp-call", "mcp one-shot call", move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(ready)));
            // The receiver is gone only when the budget already ran out.
            let _ = sender.send(outcome.unwrap_or(worker_panicked));
        });
    if let Err(error) = spawned {
        log::error!(target: "mcp", "could not spawn a worker thread: {error}");
        return Bounded::Answered(unstarted);
    }
    match receiver.recv_timeout(budget) {
        Ok(response) => Bounded::Answered(response),
        Err(mpsc::RecvTimeoutError::Timeout) => Bounded::TimedOut,
        // The worker sends on every path it returns by, so a dropped sender
        // means it died some other way: report it as the panic it was.
        Err(mpsc::RecvTimeoutError::Disconnected) => Bounded::Answered(panicked),
    }
}

/// Exit 4, with what the caller must do about a write that may have happened.
fn timed_out_outcome(target: &str, budget: Duration) -> CliOutput {
    CliOutput {
        code: exit_status::TIMED_OUT,
        stdout: String::new(),
        stderr: format!(
            "waylode-mcp: {target} did not answer within {} ms (--timeout-ms; unset, a read waits {CALL_BUDGET_ENV}, 60000 ms by default, and a write waits 600000 ms); it was stopped and its git children taken down. A write's outcome is unknown: read the state back before retrying\n",
            budget.as_millis()
        ),
    }
}

/// A JSON-RPC error. -32600..-32602 are the request's fault (an unknown
/// tool or resource, arguments that are not an object); anything else is the
/// server's, a panic included.
fn protocol_error_outcome(error: &Value, command: &str) -> CliOutput {
    let message = error["message"].as_str().unwrap_or("protocol error");
    let caller_fault = matches!(error["code"].as_i64(), Some(-32602..=-32600));
    CliOutput {
        code: if caller_fault {
            exit_status::USAGE
        } else {
            exit_status::TOOL_ERROR
        },
        stdout: String::new(),
        stderr: format!("waylode-mcp {command}: {message}\n"),
    }
}

fn call_outcome(response: &JsonRpcResponse, compact: bool) -> CliOutput {
    if let Some(error) = &response.error {
        return protocol_error_outcome(error, "call");
    }
    let result = response.result.as_ref().unwrap_or(&Value::Null);
    let text = result["content"][0]["text"].as_str().unwrap_or("");
    if result["isError"] == true {
        return CliOutput {
            code: exit_status::TOOL_ERROR,
            stdout: String::new(),
            stderr: format!("waylode-mcp call: {text}\n"),
        };
    }
    payload_outcome(text, compact, "call")
}

/// A `resources/read` answer: the one document's text, judged as a tool's
/// result is. Several contents are printed as the array they came as.
fn read_outcome(response: &JsonRpcResponse, compact: bool) -> CliOutput {
    if let Some(error) = &response.error {
        return protocol_error_outcome(error, "read");
    }
    let contents = &response.result.as_ref().unwrap_or(&Value::Null)["contents"];
    match contents.as_array().map(Vec::as_slice) {
        Some([only]) if only["text"].is_string() => {
            let text = only["text"].as_str().unwrap_or("");
            // A document over the cap is cut and relabelled (not JSON any
            // more), so it would pass as plain text: it is incomplete.
            if only["mimeType"] == resources::CUT_DOCUMENT_MIME_TYPE {
                return CliOutput {
                    code: exit_status::INCOMPLETE,
                    stdout: format!("{text}\n"),
                    stderr: "waylode-mcp read: the answer is incomplete (the document was cut at its size cap); read the equivalent tool with a narrower argument\n".into(),
                };
            }
            payload_outcome(text, compact, "read")
        }
        _ => payload_outcome(&contents.to_string(), compact, "read"),
    }
}

/// Prints a result's text: JSON pretty (or compact) with its incompleteness
/// judged, anything else as it came.
fn payload_outcome(text: &str, compact: bool, command: &str) -> CliOutput {
    let Ok(payload) = serde_json::from_str::<Value>(text) else {
        return CliOutput {
            code: exit_status::OK,
            stdout: format!("{text}\n"),
            stderr: String::new(),
        };
    };
    let incomplete = incomplete_parts(&payload);
    CliOutput {
        code: if incomplete.is_empty() {
            exit_status::OK
        } else {
            exit_status::INCOMPLETE
        },
        stdout: if compact {
            format!("{payload}\n")
        } else {
            pretty(&payload)
        },
        stderr: if incomplete.is_empty() {
            String::new()
        } else {
            format!(
                "waylode-mcp {command}: the answer is incomplete ({}); read its error fields before relying on it\n",
                incomplete.join(", ")
            )
        },
    }
}

/// Where a result says it is not whole, as paths (`agents.live.ok`,
/// `items[2].truncated`): `ok: false` or a `<facet>_ok: false`
/// (`sessions_ok`), `available: false` (DevMap's "could not look"), a
/// non-empty string `error`, `deferred: true`, `truncated: true` or
/// `deadline_expired: true`, a `walk_incomplete` that is `true` or a
/// non-empty reason (DevMap's is a string), and the result budget's own cut
/// marker ([`resources::RESULT_TRUNCATION_KEY`]), on the result or on any
/// object inside it, objects in lists included. The one thing a list changes:
/// a row's own `ok: false` (or `<x>_ok: false`) is that row's verdict, data
/// rather than a facet, and is not read, as before. At most [`MAX_INCOMPLETE_PARTS`] are
/// named, then a count of the rest, so a hostile payload cannot make stderr
/// as large as the answer.
fn incomplete_parts(payload: &Value) -> Vec<String> {
    /// Deeper than any result nests; bounds the walk on a hostile payload.
    const MAX_DEPTH: usize = 16;

    /// `in_row`: the object is inside a list. A row's own `ok: false` is its
    /// verdict (a failed event, a refused item), which is data; only the words
    /// that say the *answer* is cut are read there.
    fn says_partial(key: &str, field: &Value, in_row: bool) -> bool {
        match key {
            "deferred" | "truncated" | "deadline_expired" => *field == true,
            resources::RESULT_TRUNCATION_KEY => !field.is_null(),
            "walk_incomplete" => *field == true || field.as_str().is_some_and(|s| !s.is_empty()),
            "ok" => !in_row && *field == false,
            // A tool that could not look says so in words: DevMap's
            // `available: false` (with a `reason`) and a tool's own non-empty
            // `error`. `error: ""` is the success form of some tools and
            // `null` is none, so only a non-empty string counts.
            "available" => !in_row && *field == false,
            "error" => !in_row && field.as_str().is_some_and(|s| !s.is_empty()),
            other => !in_row && other.ends_with("_ok") && *field == false,
        }
    }

    fn walk(value: &Value, path: &str, in_row: bool, depth: usize, found: &mut Found) {
        if depth > MAX_DEPTH {
            return;
        }
        match value {
            Value::Object(object) => {
                for (key, field) in object {
                    let at = if path.is_empty() {
                        key.clone()
                    } else {
                        format!("{path}.{key}")
                    };
                    if says_partial(key, field, in_row) {
                        found.add(&at);
                    }
                    walk(field, &at, in_row, depth + 1, found);
                }
            }
            Value::Array(items) => {
                for (index, item) in items.iter().enumerate() {
                    walk(item, &format!("{path}[{index}]"), true, depth + 1, found);
                }
            }
            _ => {}
        }
    }

    #[derive(Default)]
    struct Found {
        named: Vec<String>,
        unnamed: usize,
    }
    impl Found {
        fn add(&mut self, at: &str) {
            if self.named.len() < MAX_INCOMPLETE_PARTS {
                self.named.push(at.to_owned());
            } else {
                self.unnamed += 1;
            }
        }
    }

    let mut found = Found::default();
    walk(payload, "", false, 0, &mut found);
    if found.unnamed > 0 {
        found.named.push(format!("and {} more", found.unnamed));
    }
    found.named
}

/// How many incomplete markers [`incomplete_parts`] names before counting.
const MAX_INCOMPLETE_PARTS: usize = 32;

/// The library's environment-override guard, compiled into this crate too: the
/// library's own is `#[cfg(test)]` and `pub(crate)`, so it does not exist from
/// here (as in `gitpulsed`, which includes it the same way).
#[cfg(test)]
#[path = "../test_support/env.rs"]
mod test_env;

#[cfg(test)]
mod tests {
    use super::*;

    /// The one-shot entry declares the process short-lived before it runs a
    /// command, so a shared handler's background seeded refresh runs inline
    /// instead of dying with the process (feat/mcp-cli re-review). Nothing
    /// else observed the declaration.
    #[test]
    fn the_one_shot_entry_declares_the_process_short_lived() {
        // A refused command: it runs nothing and prints nothing to stdout.
        let code = run_one_shot(&["call".to_owned(), "gitpulse_no_such_tool".to_owned()]);
        assert_eq!(code, exit_status::USAGE);
        assert!(
            waylode_lib::devmap::live::process_is_short_lived(),
            "run_one_shot must call run_process_short_lived before the command"
        );
    }

    /// A deferred and retried insights read, with its wait for budget at every
    /// spawn, still ends inside the per-call budget the watchdog enforces.
    #[test]
    fn a_deferred_and_retried_read_fits_the_call_budget() {
        let worst = mcp::WORST_CASE_DEFERRED_READ;
        assert!(
            worst < DEFAULT_CALL_BUDGET,
            "{worst:?} vs {DEFAULT_CALL_BUDGET:?}"
        );
    }

    /// A writer the test can read back after the wire's worker wrote to it.
    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl io::Write for Captured {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn result_of(id: Value, result: Value) -> JsonRpcResponse {
        JsonRpcResponse {
            jsonrpc: "2.0",
            id,
            result: Some(result),
            error: None,
        }
    }

    #[test]
    fn a_5_mib_response_is_answered_with_an_error_and_the_wire_stays_open() {
        let captured = Captured::default();
        let wire = Wire::to(captured.clone());
        let huge = result_of(json!(9), json!({ "blob": "x".repeat(5 * 1024 * 1024) }));
        assert!(
            wire.send(&huge),
            "an oversized response must be answered, not end the session"
        );
        assert!(
            !wire.broken.load(Ordering::Acquire),
            "an oversized response is the request's problem, not the wire's"
        );
        assert!(wire.send(&result_of(json!(10), json!({ "small": true }))));

        let text = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines.len(),
            2,
            "one answer per send, got {} lines",
            lines.len()
        );
        let first: Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(first["id"], 9, "the error names the request it answers");
        assert_eq!(first["error"]["code"], -32603, "{first}");
        let bytes = first["error"]["data"]["bytes"].as_u64().expect("bytes");
        let cap = first["error"]["data"]["cap"].as_u64().expect("cap");
        assert!(bytes > cap, "{bytes} should exceed {cap}");
        let second: Value = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(second["id"], 10);
        assert_eq!(second["result"]["small"], true);
    }

    #[test]
    fn the_cap_is_on_the_whole_line_and_an_error_that_cannot_fit_is_dropped() {
        let response = result_of(json!(1), json!({ "blob": "x".repeat(100) }));
        let line = serde_json::to_string(&response).unwrap().len() + 1;

        let fits = Captured::default();
        let wire = Wire::with_limits(fits.clone(), line, Duration::from_secs(1));
        assert!(wire.send(&response));
        assert_eq!(
            fits.0.lock().unwrap().len(),
            line,
            "exactly at the cap is written"
        );

        let over = Captured::default();
        let wire = Wire::with_limits(over.clone(), line + 200, Duration::from_secs(1));
        assert!(wire.send(&result_of(json!(1), json!({ "blob": "x".repeat(500) }))));
        let text = String::from_utf8(over.0.lock().unwrap().clone()).unwrap();
        let refusal: Value = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(refusal["error"]["data"]["cap"], line + 200, "{refusal}");

        let tiny = Captured::default();
        let wire = Wire::with_limits(tiny.clone(), 10, Duration::from_secs(1));
        assert!(
            wire.send(&response),
            "an unanswerable id must not end the session"
        );
        assert!(
            tiny.0.lock().unwrap().is_empty(),
            "nothing fits in ten bytes"
        );
        assert!(!wire.broken.load(Ordering::Acquire));
    }

    /// Runs `probe` with `name` set to each of `values`, then restores it.
    ///
    /// Through the repo's one sanctioned form (`bind_env`, serialized and
    /// restored on drop, also when a probe panics): raw `set_var` in a test is
    /// what `hermetic_contract` refuses.
    fn with_env(name: &str, values: &[&str], mut probe: impl FnMut(&str)) {
        let serial = crate::test_env::env_serial();
        for value in values {
            let _binding = crate::test_env::bind_env(&serial).set(name, value);
            probe(value);
        }
    }

    /// Attack 3: the test-only cap may only lower the cap.
    #[test]
    fn the_test_only_response_cap_can_never_raise_the_cap() {
        with_env(
            MAX_RESPONSE_ENV,
            &[
                "4194305",
                "99999999999999",
                "18446744073709551615",
                "18446744073709551616",
                "+99999999",
                "-1",
                "0",
                "abc",
                " 1",
                "1e9",
                "",
            ],
            |value| {
                assert!(
                    response_cap() <= MAX_FRAME_BYTES,
                    "{value:?} raised the cap to {}",
                    response_cap()
                );
            },
        );
    }

    /// Attack 3: an unbounded write window is a hung session. 0 and garbage fall
    /// back to the default; a huge value must be clamped, not honoured.
    #[test]
    fn the_write_timeout_is_bounded_whatever_the_environment_says() {
        const CEILING: Duration = Duration::from_secs(10 * 60);
        with_env(
            WRITE_TIMEOUT_ENV,
            &[
                "0",
                "-1",
                "abc",
                "",
                "600000",
                "86400000",
                "99999999999",
                "18446744073709551615",
            ],
            |value| {
                let window = write_timeout();
                assert!(!window.is_zero(), "{value:?} gave a zero write window");
                assert!(
                    window <= CEILING,
                    "{value:?} gave a {window:?} write window: a reader that stops reading hangs the session that long"
                );
            },
        );
    }

    /// Attack 3, same helper: the per-request deadline is unbounded too.
    #[test]
    fn the_call_budget_is_bounded_whatever_the_environment_says() {
        const CEILING: Duration = Duration::from_secs(60 * 60);
        with_env(
            CALL_BUDGET_ENV,
            &["86400000", "18446744073709551615"],
            |value| {
                let window = call_budget();
                assert!(
                    window <= CEILING,
                    "{value:?} gave a {window:?} request deadline"
                );
            },
        );
    }

    /// Attack 1: cap-1, cap and cap+1 on the whole line, newline included.
    #[test]
    fn the_whole_line_is_measured_at_cap_minus_one_cap_and_cap_plus_one() {
        let response = result_of(json!(1), json!({ "blob": "x".repeat(600) }));
        let size = serde_json::to_string(&response).unwrap().len() + 1;
        for (cap, written) in [(size + 1, true), (size, true), (size - 1, false)] {
            let sink = Captured::default();
            let wire = Wire::with_limits(sink.clone(), cap, Duration::from_secs(1));
            assert!(wire.send(&response), "cap {cap}");
            let text = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
            assert!(
                text.ends_with('\n') && text.lines().count() == 1,
                "cap {cap}"
            );
            assert!(text.len() <= cap, "cap {cap}: wrote {} bytes", text.len());
            let line: Value = serde_json::from_str(text.trim()).unwrap();
            assert_eq!(
                line.get("result").is_some(),
                written,
                "cap {cap}: {line:.120}"
            );
            if !written {
                assert_eq!(line["error"]["data"]["bytes"], size);
            }
        }
    }

    /// Attack 4: a reader that closes mid-frame ends the session, and nothing is
    /// written after the failure.
    #[test]
    fn a_reader_that_closes_mid_frame_ends_the_session_and_nothing_more_is_written() {
        struct Breaks(Arc<Mutex<usize>>);
        impl io::Write for Breaks {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                let mut written = self.0.lock().unwrap();
                if *written >= 10 {
                    return Err(io::Error::from(io::ErrorKind::BrokenPipe));
                }
                let take = bytes.len().min(10 - *written);
                *written += take;
                Ok(take)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let count = Arc::new(Mutex::new(0));
        let wire = Wire::with_limits(Breaks(count.clone()), 4096, Duration::from_secs(1));
        assert!(!wire.send(&result_of(json!(1), json!({ "a": "b".repeat(200) }))));
        assert!(wire.broken.load(Ordering::Acquire));
        assert!(!wire.send(&result_of(json!(2), json!({}))));
        assert_eq!(*count.lock().unwrap(), 10);
    }

    /// Attack 4: a reader that takes one byte per interval is judged stalled once
    /// the window passes, the session ends promptly, and the detached writer
    /// finishes its line without a second frame ever following it.
    #[test]
    fn a_one_byte_at_a_time_reader_is_judged_stalled_and_no_second_frame_follows() {
        #[derive(Clone, Default)]
        struct Trickle(Arc<Mutex<Vec<u8>>>);
        impl io::Write for Trickle {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                std::thread::sleep(Duration::from_millis(40));
                self.0.lock().unwrap().push(bytes[0]);
                Ok(1)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let sink = Trickle::default();
        let wire = Wire::with_limits(sink.clone(), 4096, Duration::from_millis(200));
        let started = Instant::now();
        assert!(!wire.send(&result_of(json!(1), json!({ "a": "b".repeat(60) }))));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        assert!(!wire.send(&result_of(json!(2), json!({ "second": true }))));
        std::thread::sleep(Duration::from_secs(5));
        let text = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
        assert_eq!(text.lines().count(), 1, "{text}");
        assert!(!text.contains("second"));
    }

    #[test]
    fn a_request_id_that_alone_overflows_the_refusal_is_answered_with_a_null_id() {
        let sink = Captured::default();
        let wire = Wire::with_limits(sink.clone(), 512, Duration::from_secs(1));
        let id = json!("i".repeat(600));
        assert!(wire.send(&result_of(id, json!({ "blob": "x".repeat(5000) }))));
        let text = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
        let line: Value = serde_json::from_str(text.trim()).expect("one JSON-RPC line");
        assert_eq!(line["id"], Value::Null, "{line}");
        assert_eq!(line["error"]["code"], -32603);
        assert!(line["error"]["data"]["bytes"].as_u64().unwrap() > 5000);
        assert!(text.len() <= 512);
        assert!(!wire.broken.load(Ordering::Acquire));
    }

    #[test]
    fn a_writer_that_stalls_past_the_write_window_ends_the_session() {
        struct Stalled;
        impl io::Write for Stalled {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                std::thread::sleep(Duration::from_secs(3));
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let wire = Wire::with_limits(Stalled, 1024, Duration::from_millis(150));
        let started = Instant::now();
        assert!(
            !wire.send(&result_of(json!(1), json!({}))),
            "a stalled client ends the session"
        );
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(wire.broken.load(Ordering::Acquire));
        assert!(
            !wire.send(&result_of(json!(2), json!({}))),
            "nothing is written after a possibly partial line"
        );
    }

    #[test]
    fn a_request_whose_thread_cannot_start_is_still_answered_once() {
        let request: JsonRpcRequest = serde_json::from_value(json!({
            "jsonrpc": "2.0", "id": 7, "method": "tools/list"
        }))
        .unwrap();
        let Accepted::Ready(ready) = mcp::accept(request, &mut Era::Legacy) else {
            panic!("a legacy tools/list is dispatched");
        };
        let captured = Captured::default();
        let wire = Arc::new(Wire::to(captured.clone()));
        let watchlist = Arc::new(Watchlist::default());
        let in_flight = Arc::new(AtomicUsize::new(1));
        dispatch_with(
            |_| Err(io::Error::other("no threads left")),
            ready,
            Arc::clone(&wire),
            Arc::clone(&watchlist),
            Arc::clone(&in_flight),
            Duration::from_secs(30),
        );

        let start = Instant::now();
        while captured.0.lock().unwrap().is_empty() && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        let text = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 1, "exactly one answer, got {text:?}");
        let answer: Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(answer["id"], 7, "the answer names the request");
        assert_eq!(answer["error"]["data"]["ran"], false, "{answer}");
        assert_eq!(in_flight.load(Ordering::Acquire), 0, "the slot is released");
        let queue = watchlist.queue.lock().unwrap();
        assert!(
            queue
                .iter()
                .all(|entry| entry.answered.load(Ordering::Acquire)),
            "the watchdog must not answer it a second time"
        );
    }
}

#[cfg(test)]
mod cli_tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    fn no_reader(source: &str, _within: Duration) -> Result<String, String> {
        panic!("nothing should be read, asked for {source}")
    }

    fn parse(list: &[&str]) -> Result<CliCommand, String> {
        parse_command(&args(list), &mcp::tools(), &no_reader)
    }

    fn response(result: Value) -> JsonRpcResponse {
        JsonRpcResponse {
            jsonrpc: "2.0",
            id: json!(1),
            result: Some(result),
            error: None,
        }
    }

    /// A tool call through the real server path, with room to finish.
    fn call_tool(tool: &str, arguments: Value) -> JsonRpcResponse {
        let request = cli_request(
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        );
        match run_bounded(request, Duration::from_secs(120), mcp::run) {
            Bounded::Answered(response) => response,
            Bounded::TimedOut => panic!("{tool} did not answer in 120 s"),
        }
    }

    fn text_result(payload: &Value) -> JsonRpcResponse {
        response(json!({
            "content": [{ "type": "text", "text": payload.to_string() }],
            "isError": false
        }))
    }

    #[test]
    fn one_shot_commands_are_routed_and_other_arguments_still_refused() {
        assert_eq!(
            invocation(&args(&["call", "waylode_status"])),
            Invocation::Command(args(&["call", "waylode_status"]))
        );
        assert_eq!(
            invocation(&args(&["tools"])),
            Invocation::Command(args(&["tools"]))
        );
        assert_eq!(
            invocation(&args(&["describe", "x"])),
            Invocation::Command(args(&["describe", "x"]))
        );
        assert_eq!(
            invocation(&args(&["read", "waylode://server/manifest"])),
            Invocation::Command(args(&["read", "waylode://server/manifest"]))
        );
        // Only the first argument selects a command.
        assert_eq!(
            invocation(&args(&["--json", "call"])),
            Invocation::Unknown("--json call".into())
        );
        assert_eq!(
            invocation(&args(&["serve"])),
            Invocation::Unknown("serve".into())
        );
        assert_eq!(invocation(&[]), Invocation::Serve);
    }

    #[test]
    fn a_gitpulse_alias_is_found_and_still_needs_write_for_a_write_tool() {
        let catalog = mcp::tools();
        let status = find_tool(&catalog, "gitpulse_status").unwrap();
        assert_eq!(status["name"], "waylode_status");
        assert!(is_read_only(status), "{status}");
        let add = find_tool(&catalog, "gitpulse_add_task").unwrap();
        assert!(!is_read_only(add), "{add}");
        let refused = parse(&["call", "gitpulse_add_task", "repo_path=/r", "title=t"]).unwrap_err();
        assert!(refused.contains("--write"), "{refused}");
        let unknown = find_tool(&catalog, "gitpulse_no_such_tool").unwrap_err();
        assert!(unknown.contains("gitpulse_no_such_tool"), "{unknown}");
        // `describe` also resolves legacy aliases via `find_tool`.
        assert_eq!(
            parse(&["describe", "gitpulse_status"]),
            Ok(CliCommand::Describe {
                tool: "gitpulse_status".into()
            })
        );
        let described = execute(
            CliCommand::Describe {
                tool: "gitpulse_status".into(),
            },
            &catalog,
        );
        assert_eq!(described.code, exit_status::OK, "{}", described.stderr);
        let desc_json: Value = serde_json::from_str(&described.stdout).unwrap();
        assert_eq!(desc_json["name"], "waylode_status");
    }

    #[test]
    fn a_read_tool_runs_without_write_and_a_write_tool_does_not() {
        let catalog = mcp::tools();
        let status = find_tool(&catalog, "waylode_status").unwrap();
        assert!(is_read_only(status), "{status}");
        let add = find_tool(&catalog, "waylode_add_task").unwrap();
        assert!(!is_read_only(add), "{add}");

        assert_eq!(
            parse(&["call", "waylode_status", "repo_path=/r"]),
            Ok(CliCommand::Call {
                tool: "waylode_status".into(),
                arguments: json!({ "repo_path": "/r" }),
                compact: false,
                timeout: call_budget()
            })
        );
        let refused = parse(&["call", "waylode_add_task", "repo_path=/r", "title=t"]).unwrap_err();
        assert!(refused.contains("--write"), "{refused}");
        assert!(parse(&[
            "call",
            "waylode_add_task",
            "repo_path=/r",
            "title=t",
            "--write"
        ])
        .is_ok());
    }

    /// Every tool without `readOnlyHint: true` needs --write, including one
    /// that carries no annotation at all: the default is the cautious one.
    #[test]
    fn a_tool_without_a_read_only_claim_is_a_write() {
        assert!(!is_read_only(&json!({ "name": "x" })));
        assert!(!is_read_only(
            &json!({ "name": "x", "annotations": { "readOnlyHint": "true" } })
        ));
        for tool in mcp::tools() {
            let name = tool["name"].as_str().unwrap();
            let without = parse_command(
                &args(&["call", name]),
                std::slice::from_ref(&tool),
                &no_reader,
            );
            if is_read_only(&tool) {
                assert!(without.is_ok(), "{name}: {without:?}");
            } else {
                assert!(without.unwrap_err().contains("--write"), "{name}");
            }
        }
    }

    #[test]
    fn key_value_arguments_are_typed_by_the_schema() {
        let catalog = mcp::tools();
        // A string property keeps digits and JSON-looking text as text.
        let Ok(CliCommand::Call { arguments, .. }) =
            parse(&["call", "waylode_status", "repo_path=42"])
        else {
            panic!("parse failed")
        };
        assert_eq!(arguments, json!({ "repo_path": "42" }));

        // An integer property takes JSON, and text that is not JSON is refused
        // with the type it wanted rather than sent as a string.
        let sessions = find_tool(&catalog, "waylode_sessions").unwrap();
        assert_eq!(
            sessions["inputSchema"]["properties"]["limit"]["type"],
            "integer"
        );
        assert_eq!(typed_value(sessions, "limit", "5"), Ok(json!(5)));
        let refused = typed_value(sessions, "limit", "five").unwrap_err();
        assert!(refused.contains("integer"), "{refused}");

        // A key the tool does not take names the keys it does.
        let refused = typed_value(sessions, "lmit", "5").unwrap_err();
        assert!(
            refused.contains("limit") && refused.contains("repo_path"),
            "{refused}"
        );

        // A value may itself contain '='.
        let Ok(CliCommand::Call { arguments, .. }) =
            parse(&["call", "waylode_status", "repo_path=/a=b"])
        else {
            panic!("parse failed")
        };
        assert_eq!(arguments, json!({ "repo_path": "/a=b" }));
    }

    #[test]
    fn json_arguments_come_inline_from_stdin_or_a_file_and_never_twice() {
        let tools = mcp::tools();
        let reader = |source: &str, _within: Duration| -> Result<String, String> {
            assert!(source == "-" || source == "@brief.json", "{source}");
            Ok(r#"{"repo_path":"/r","limit":3}"#.to_owned())
        };
        for source in ["-", "@brief.json"] {
            let parsed = parse_command(
                &args(&["call", "waylode_sessions", "--json", source]),
                &tools,
                &reader,
            );
            assert_eq!(
                parsed,
                Ok(CliCommand::Call {
                    tool: "waylode_sessions".into(),
                    arguments: json!({ "repo_path": "/r", "limit": 3 }),
                    compact: false,
                    timeout: call_budget()
                })
            );
        }
        let inline = parse(&[
            "call",
            "waylode_status",
            "--json",
            r#"{"repo_path":"/r"}"#,
            "--compact",
        ]);
        assert_eq!(
            inline,
            Ok(CliCommand::Call {
                tool: "waylode_status".into(),
                arguments: json!({ "repo_path": "/r" }),
                compact: true,
                timeout: call_budget()
            })
        );

        // The same key from both forms, or twice in one, is refused: neither
        // copy silently wins.
        for list in [
            &[
                "call",
                "waylode_status",
                "--json",
                r#"{"repo_path":"/a"}"#,
                "repo_path=/b",
            ][..],
            &["call", "waylode_status", "repo_path=/a", "repo_path=/a"],
        ] {
            let refused = parse(list).unwrap_err();
            assert!(refused.contains("twice"), "{list:?}: {refused}");
        }
        for (list, wanted) in [
            (&["call", "waylode_status", "--json", "[1]"][..], "object"),
            (&["call", "waylode_status", "--json", "{"], "not JSON"),
            (&["call", "waylode_status", "--json"], "needs a value"),
            (
                &["call", "waylode_status", "--json", "{}", "--json", "{}"],
                "twice",
            ),
        ] {
            let refused = parse(list).unwrap_err();
            assert!(refused.contains(wanted), "{list:?}: {refused}");
        }
    }

    #[test]
    fn a_malformed_command_line_is_refused_before_anything_runs() {
        for (list, wanted) in [
            (&["call"][..], "needs a tool name"),
            (&["call", "--write"], "needs a tool name"),
            (&["call", "waylode_nope"], "unknown tool"),
            (&["call", "waylode_status", "--yes"], "unknown option"),
            (&["call", "waylode_status", "repo_path"], "key=value"),
            (&["describe"], "exactly one"),
            (&["describe", "waylode_nope"], "unknown tool"),
            (&["tools", "--all"], "only --json"),
        ] {
            let refused = parse(list).unwrap_err();
            assert!(refused.contains(wanted), "{list:?}: {refused}");
        }
    }

    #[test]
    fn the_read_source_is_bounded_and_named_in_its_errors() {
        let missing = read_argument_source("@/no/such/gitpulse-cli-brief.json").unwrap_err();
        assert!(
            missing.contains("/no/such/gitpulse-cli-brief.json"),
            "{missing}"
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.json");
        std::fs::write(&path, vec![b' '; mcp::MAX_FRAME_BYTES + 1]).unwrap();
        let refused = read_argument_source(&format!("@{}", path.display())).unwrap_err();
        assert!(refused.contains("larger than"), "{refused}");
    }

    /// A `--json` source that never ends is a stall (exit 4), not a hang: a
    /// FIFO nobody opens blocks the open itself, and the read gives up at the
    /// deadline. A source that ends in time is read as before.
    #[test]
    #[cfg(unix)]
    fn a_json_source_that_never_ends_stalls_at_the_deadline() {
        use waylode_lib::procguard::LockedSpawn;
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("brief.fifo");
        assert!(std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status_locked()
            .expect("mkfifo")
            .success());
        let started = Instant::now();
        let stalled = read_argument_source_within(
            &format!("@{}", fifo.display()),
            Duration::from_millis(200),
        );
        assert!(
            matches!(stalled, Err(ReadFailure::Stalled(ref why)) if why.contains("200 ms")),
            "{stalled:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(5));

        let file = dir.path().join("brief.json");
        std::fs::write(&file, r#"{"a":1}"#).unwrap();
        let read =
            read_argument_source_within(&format!("@{}", file.display()), Duration::from_secs(30));
        assert!(
            matches!(read, Ok(ref text) if text == r#"{"a":1}"#),
            "{read:?}"
        );
        let missing = read_argument_source_within(
            "@/no/such/gitpulse-cli-brief.json",
            Duration::from_secs(30),
        );
        assert!(
            matches!(missing, Err(ReadFailure::Failed(_))),
            "{missing:?}"
        );
    }

    /// Every shape a result can say "not whole" in exits 3 and is named: a
    /// facet inside a list, a deadline, DevMap's string-valued
    /// `walk_incomplete`, the budget's own marker, a resource cut at its cap.
    #[test]
    fn every_incomplete_shape_is_named_and_exits_three() {
        for (payload, named) in [
            (
                json!({ "items": [{ "ok": true }, { "truncated": true }] }),
                "items[1].truncated",
            ),
            (
                json!({ "rows": [[{ "deferred": true }]] }),
                "rows[0][0].deferred",
            ),
            (
                json!({ "ok": true, "deadline_expired": true }),
                "deadline_expired",
            ),
            (
                json!({ "ok": true, "walk_incomplete": "file walk stopped at 5000 files" }),
                "walk_incomplete",
            ),
            (
                json!({ "a": { "walk_incomplete": true } }),
                "a.walk_incomplete",
            ),
            (
                json!({ resources::RESULT_TRUNCATION_KEY: { "arrays": [] } }),
                resources::RESULT_TRUNCATION_KEY,
            ),
            // A tool that could not look says so in words, not only in `ok`.
            (
                json!({ "available": false, "reason": "REPOSITORY_TRUST_REQUIRED: x" }),
                "available",
            ),
            (json!({ "a": { "available": false } }), "a.available"),
            (json!({ "error": "REPOSITORY_TRUST_REQUIRED: x" }), "error"),
            // `read gitpulse://server/health` on a host without `manvi`: the
            // command gate cannot run, so the component reports itself
            // unavailable and the read is not a clean one.
            (
                json!({
                    "version": "x",
                    "harness": { "available": false, "error": "no manvi" },
                    "commandGate": "absent: no manvi",
                }),
                "harness.available",
            ),
            (
                json!({ "ledger": { "catch_up": { "error": "unreadable" } } }),
                "ledger.catch_up.error",
            ),
        ] {
            let outcome = call_outcome(&text_result(&payload), true);
            assert_eq!(
                outcome.code,
                exit_status::INCOMPLETE,
                "{payload}: {outcome:?}"
            );
            assert!(
                outcome.stderr.contains(named),
                "{payload}: {}",
                outcome.stderr
            );
            assert!(!outcome.stdout.is_empty());
        }
        // What is not a marker stays complete: an empty or false reason, a
        // false flag, a row's own verdict, and plain rows.
        for payload in [
            json!({ "ok": true, "walk_incomplete": "", "deadline_expired": false }),
            json!({ "walk_incomplete": false, "items": [{ "ok": true, "truncated": false }] }),
            json!({ "items": [1, "ok", null, { "ok": false, "sessions_ok": false }] }),
            // `error: ""` is the success form of some tools; `null` is none.
            json!({ "ok": true, "error": "", "available": true }),
            json!({ "error": null, "merged": { "error": null } }),
            // A row's own `available` / `error` is that row's verdict.
            json!({ "items": [{ "available": false }, { "error": "this row failed" }] }),
        ] {
            let outcome = call_outcome(&text_result(&payload), true);
            assert_eq!(outcome.code, exit_status::OK, "{payload}: {outcome:?}");
        }
        // Stderr stays small however many markers a payload carries.
        let many =
            json!({ "items": (0..500).map(|_| json!({ "truncated": true })).collect::<Vec<_>>() });
        let outcome = call_outcome(&text_result(&many), true);
        assert_eq!(outcome.code, exit_status::INCOMPLETE);
        assert!(
            outcome.stderr.contains("and 468 more"),
            "{}",
            outcome.stderr
        );
        assert!(outcome.stderr.len() < 2048, "{}", outcome.stderr.len());

        // A resource cut at its document cap is relabelled text/plain with a
        // notice: still incomplete. The same text under application/json is
        // not judged by its wording.
        let cut = response(json!({ "contents": [{
            "uri": "waylode://status/x",
            "mimeType": resources::CUT_DOCUMENT_MIME_TYPE,
            "text": "{ \"a\": 1\n\n… truncated: document is 9 bytes, capped at 4 bytes as carried on the wire."
        }] }));
        let outcome = read_outcome(&cut, true);
        assert_eq!(outcome.code, exit_status::INCOMPLETE, "{outcome:?}");
        assert!(outcome.stdout.contains("… truncated"), "{}", outcome.stdout);
        assert!(outcome.stderr.contains("size cap"), "{}", outcome.stderr);
        let whole = response(json!({ "contents": [{
            "uri": "waylode://status/x",
            "mimeType": "application/json",
            "text": "{\"a\":1}"
        }] }));
        assert_eq!(read_outcome(&whole, true).code, exit_status::OK);
    }

    #[test]
    fn exit_status_tells_a_complete_answer_from_a_partial_one_and_from_an_error() {
        let complete = call_outcome(&text_result(&json!({ "ok": true })), true);
        assert_eq!(complete.code, exit_status::OK);
        assert_eq!(complete.stdout, "{\"ok\":true}\n");
        assert!(complete.stderr.is_empty());

        // A top-level refusal, a deferral, a capped scan, a budget cut, and a
        // facet that could not scan anywhere inside a result that otherwise
        // succeeded are all partial, and each is named by its path.
        for (payload, named) in [
            (json!({ "ok": false, "error": "e" }), "ok"),
            (
                json!({ "deferred": true, "retry_after_ms": 125 }),
                "deferred",
            ),
            (json!({ "items": [], "truncated": true }), "truncated"),
            (
                json!({ "items": [], "result_truncation": { "budget_bytes": 1 } }),
                "result_truncation",
            ),
            (json!({ "items": [], "sessions_ok": false }), "sessions_ok"),
            (
                json!({ "worktrees": { "ok": false, "error": "e" }, "ledger": { "ok": true } }),
                "worktrees.ok",
            ),
            (
                json!({ "ok": true, "agents": { "ok": true, "live": { "ok": false } } }),
                "agents.live.ok",
            ),
        ] {
            let partial = call_outcome(&text_result(&payload), false);
            assert_eq!(partial.code, exit_status::INCOMPLETE, "{payload}");
            assert!(
                !partial.stdout.is_empty(),
                "the partial answer is still printed"
            );
            assert!(
                partial.stderr.contains(named),
                "{payload}: {}",
                partial.stderr
            );
        }
        // Rows in a list are data, not facets; and flags that say "whole"
        // are not flags.
        let rows = call_outcome(
            &text_result(
                &json!({ "items": [{ "ok": false }], "ok": true, "truncated": false, "sessions_ok": true }),
            ),
            false,
        );
        assert_eq!(rows.code, exit_status::OK, "{rows:?}");

        let refused = call_outcome(
            &response(
                json!({ "content": [{ "type": "text", "text": "bad limit" }], "isError": true }),
            ),
            false,
        );
        assert_eq!(refused.code, exit_status::TOOL_ERROR);
        assert!(refused.stdout.is_empty());
        assert!(refused.stderr.contains("bad limit"));

        let unknown = JsonRpcResponse {
            jsonrpc: "2.0",
            id: json!(1),
            result: None,
            error: Some(json!({ "code": -32602, "message": "Unknown tool: x" })),
        };
        assert_eq!(call_outcome(&unknown, false).code, exit_status::USAGE);
        let internal = JsonRpcResponse {
            error: Some(json!({ "code": -32603, "message": "boom" })),
            ..unknown
        };
        assert_eq!(call_outcome(&internal, false).code, exit_status::TOOL_ERROR);
    }

    /// The call goes through the server's own request path: the schema refusal
    /// a host would get is the refusal the command line gets.
    #[test]
    fn a_call_is_validated_by_the_server_path() {
        let refused = call_outcome(&call_tool("gitpulse_status", json!({})), false);
        assert_eq!(refused.code, exit_status::TOOL_ERROR, "{refused:?}");
        assert!(refused.stderr.contains("repo_path"), "{}", refused.stderr);
        let unknown = call_outcome(&call_tool("gitpulse_nope", json!({})), false);
        assert_eq!(unknown.code, exit_status::USAGE, "{unknown:?}");
    }

    /// Every example the help text and the skills show parses, names only keys
    /// the tool takes, and carries every key its schema requires. Nothing runs.
    #[test]
    fn every_documented_example_parses_with_its_required_arguments() {
        let catalog = mcp::tools();
        let brief = |source: &str, _within: Duration| -> Result<String, String> {
            match source {
                "-" => Ok(r#"{"repo_path":"/abs/repo","title":"..."}"#.to_owned()),
                "@claim.json" => Ok(
                    r#"{"repo_path":"/abs/repo","agent_id":"a","branch":"b","claimed_files":["src/lib.rs"]}"#
                        .to_owned(),
                ),
                other => panic!("no example reads {other}"),
            }
        };
        let examples: [&[&str]; 13] = [
            &["call", "gitpulse_insights", "repo_path=/abs/repo"],
            &[
                "call",
                "gitpulse_list_tasks",
                "repo_path=/abs/repo",
                "limit=20",
            ],
            &[
                "call",
                "gitpulse_list_tasks",
                "repo_path=/abs/repo",
                "limit=50",
            ],
            &["call", "gitpulse_add_task", "--json", "-", "--write"],
            &["call", "gitpulse_add_task", "--write", "--json", "-"],
            &[
                "call",
                "gitpulse_collision_risk",
                "repo_path=/abs/repo",
                "path=src/lib.rs",
                "--compact",
            ],
            &[
                "call",
                "gitpulse_complete_task",
                "--write",
                "repo_path=/abs/repo",
                "task_id=ft-0",
                "status=done",
                "summary=...",
            ],
            &["describe", "gitpulse_insights"],
            &["read", "gitpulse://server/manifest"],
            &[
                "call",
                "gitpulse_collision_risk",
                "repo_path=/abs/repo",
                "path=src/lib.rs",
            ],
            &["call", "gitpulse_worktree_radar", "repo_path=/abs/repo"],
            &[
                "call",
                "gitpulse_active_changes",
                "repo_path=/abs/repo",
                "limit=50",
            ],
            &[
                "call",
                "gitpulse_worktree_claim",
                "--write",
                "--json",
                "@claim.json",
            ],
        ];
        for example in examples {
            let parsed = parse_command(&args(example), &catalog, &brief)
                .unwrap_or_else(|e| panic!("{example:?}: {e}"));
            let CliCommand::Call {
                tool, arguments, ..
            } = parsed
            else {
                continue;
            };
            let schema = &find_tool(&catalog, &tool).unwrap()["inputSchema"];
            for required in schema["required"].as_array().into_iter().flatten() {
                let key = required.as_str().unwrap();
                assert!(arguments.get(key).is_some(), "{example:?} lacks {key}");
            }
            if let Some(status) = arguments.get("status") {
                let allowed = &schema["properties"]["status"]["enum"];
                assert!(
                    allowed.as_array().is_some_and(|a| a.contains(status)),
                    "{example:?}: {status} not in {allowed}"
                );
            }
        }
        assert!(parse(&["tools"]).is_ok());
    }

    /// A call that outlives its budget is reported as timed out, not waited
    /// on; one that panics is a tool error, and the process is still there to
    /// say so.
    #[test]
    fn a_call_past_its_deadline_times_out_and_a_panic_is_a_tool_error() {
        let request = || {
            cli_request(
                "tools/call",
                json!({ "name": "gitpulse_status", "arguments": {} }),
            )
        };
        let started = Instant::now();
        let slow = run_bounded(request(), Duration::from_millis(20), |ready| {
            std::thread::sleep(Duration::from_secs(5));
            ready.panicked()
        });
        assert!(matches!(slow, Bounded::TimedOut), "{slow:?}");
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "it waited for the worker"
        );

        let timed_out = timed_out_outcome("gitpulse_status", Duration::from_millis(20));
        assert_eq!(timed_out.code, exit_status::TIMED_OUT);
        assert!(timed_out.stdout.is_empty());
        assert!(timed_out.stderr.contains("20 ms"), "{}", timed_out.stderr);
        assert!(
            timed_out.stderr.contains("outcome is unknown"),
            "{}",
            timed_out.stderr
        );

        let Bounded::Answered(panicked) =
            run_bounded(request(), Duration::from_secs(5), |_| panic!("injected"))
        else {
            panic!("a panic was reported as a timeout")
        };
        let outcome = call_outcome(&panicked, false);
        assert_eq!(outcome.code, exit_status::TOOL_ERROR, "{outcome:?}");
        assert!(outcome.stderr.contains("panicked"), "{}", outcome.stderr);
    }

    #[test]
    fn timeout_ms_is_a_positive_bounded_number_given_once() {
        let Ok(CliCommand::Call { timeout, .. }) = parse(&[
            "call",
            "gitpulse_status",
            "repo_path=/r",
            "--timeout-ms",
            "1500",
        ]) else {
            panic!("parse failed")
        };
        assert_eq!(timeout, Duration::from_millis(1500));
        let Ok(CliCommand::Read { timeout, .. }) = parse(&[
            "read",
            "gitpulse://server/manifest",
            "--timeout-ms",
            "600000",
        ]) else {
            panic!("parse failed")
        };
        assert_eq!(timeout, MAX_ENV_WINDOW);
        // A read waits the server's budget by default; a write the longest
        // window, since stopping it midway would leave it half done.
        let Ok(CliCommand::Call { timeout, .. }) =
            parse(&["call", "gitpulse_status", "repo_path=/r"])
        else {
            panic!("parse failed")
        };
        assert_eq!(timeout, call_budget());
        let Ok(CliCommand::Call { timeout, .. }) = parse(&[
            "call",
            "gitpulse_add_task",
            "repo_path=/r",
            "title=t",
            "--write",
        ]) else {
            panic!("parse failed")
        };
        assert_eq!(timeout, MAX_ENV_WINDOW);
        for bad in [
            &["call", "gitpulse_status", "--timeout-ms", "0"][..],
            &["call", "gitpulse_status", "--timeout-ms", "abc"],
            &["call", "gitpulse_status", "--timeout-ms", "-5"],
            &["call", "gitpulse_status", "--timeout-ms", "600001"],
            &["call", "gitpulse_status", "--timeout-ms"],
            &[
                "call",
                "gitpulse_status",
                "--timeout-ms",
                "5",
                "--timeout-ms",
                "6",
            ],
            &["read", "gitpulse://server/manifest", "--timeout-ms", "0"],
        ] {
            let refused = parse(bad).unwrap_err();
            assert!(refused.contains("--timeout-ms"), "{bad:?}: {refused}");
        }
    }

    #[test]
    fn read_takes_one_uri_and_its_own_options() {
        assert_eq!(
            parse(&["read", "gitpulse://server/manifest", "--compact"]),
            Ok(CliCommand::Read {
                uri: "gitpulse://server/manifest".into(),
                compact: true,
                timeout: call_budget()
            })
        );
        for bad in [
            &["read"][..],
            &["read", "--compact"],
            &["read", "gitpulse://a", "gitpulse://b"],
            &["read", "gitpulse://a", "--write"],
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }

    /// `read` goes through the server's resource path: the manifest is there,
    /// and a URI the server does not address is the caller's error.
    #[test]
    fn read_answers_from_the_server_resource_path() {
        let catalog = mcp::tools();
        let read = |uri: &str| {
            execute(
                CliCommand::Read {
                    uri: uri.into(),
                    compact: true,
                    timeout: Duration::from_secs(120),
                },
                &catalog,
            )
        };
        let manifest = read("waylode://server/manifest");
        assert_eq!(manifest.code, exit_status::OK, "{manifest:?}");
        let parsed: Value = serde_json::from_str(&manifest.stdout).expect("JSON on stdout");
        assert!(parsed.is_object(), "{parsed}");
        let unknown = read("waylode://no-such-resource");
        assert_eq!(unknown.code, exit_status::USAGE, "{unknown:?}");
        assert!(unknown.stdout.is_empty());
        assert!(
            unknown.stderr.starts_with("waylode-mcp read:"),
            "{}",
            unknown.stderr
        );
    }

    /// The doctor reads the second line; the first stays what it was.
    #[test]
    fn the_version_names_every_one_shot_command() {
        let text = version_text();
        let mut lines = text.lines();
        assert_eq!(
            lines.next(),
            Some(format!("{} {}", mcp::SERVER_NAME, mcp::server_version()).as_str())
        );
        assert_eq!(
            lines.next(),
            Some("commands: tools, describe, call, read, trust")
        );
        assert_eq!(lines.next(), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_non_utf8_argument_is_named_by_position_not_a_panic() {
        use std::os::unix::ffi::OsStringExt;
        let bad = std::ffi::OsString::from_vec(vec![b'/', 0xff, b'x']);
        let args = vec!["trust".into(), bad];
        assert!(matches!(utf8_arguments(args.into_iter()), Err((2, _))));
        let ok: Vec<std::ffi::OsString> = vec!["trust".into(), "/a".into()];
        assert_eq!(
            utf8_arguments(ok.into_iter()),
            Ok(vec!["trust".to_string(), "/a".to_string()])
        );
    }

    #[test]
    fn trust_is_a_routed_command_not_an_unknown_argument() {
        assert_eq!(
            invocation(&args(&["trust", "--list"])),
            Invocation::Command(args(&["trust", "--list"]))
        );
        for form in [
            "trust <path>",
            "--yes <path>",
            "--folder <dir>",
            "--list",
            "--revoke <path>",
        ] {
            assert!(usage(false).contains(form), "--help lacks `trust {form}`");
        }
    }

    #[test]
    fn help_for_an_agent_names_no_flag_that_skips_the_terminal() {
        let person = usage(false);
        assert!(person.contains("--yes <path>") && !person.contains("{TRUST"));
        let agent = usage(true);
        assert!(!agent.contains("--yes"), "{agent}");
        assert!(!agent.contains("{TRUST"), "{agent}");
        assert!(agent.contains("the person's step"), "{agent}");
        assert!(agent.contains("trust --list | --revoke <path>"), "{agent}");
        // Everything outside the trust text is the same for both readers.
        let strip = |text: &str| {
            let a = text.find("    waylode-mcp trust").unwrap();
            let b = text.find("With no arguments").unwrap();
            let c = text.find("`trust` ").unwrap();
            let d = text.find("A key=value").unwrap();
            format!("{}{}{}", &text[..a], &text[b..c], &text[d..])
        };
        assert_eq!(strip(&person), strip(&agent));
    }

    /// The desktop build grants in the app. `trust` there says so and fails,
    /// where it used to be exit 2 and "unexpected argument".
    #[cfg(feature = "gui")]
    #[test]
    fn trust_on_the_desktop_build_points_at_the_app_and_exits_1() {
        let notice = desktop_trust_notice();
        assert_eq!(notice.code, 1);
        assert!(notice.stdout.is_empty());
        assert!(
            notice.stderr.contains(&format!(
                "Waylode app on this {}",
                if cfg!(target_os = "macos") {
                    "Mac"
                } else {
                    "computer"
                }
            )),
            "{}",
            notice.stderr
        );
        assert!(
            notice.stderr.contains("Trust and Open"),
            "{}",
            notice.stderr
        );
        assert!(!notice.stderr.contains("unexpected argument"));
    }

    /// The wording follows the platform, not the one the notice was first written on.
    #[cfg(feature = "gui")]
    #[test]
    fn the_desktop_trust_notice_names_the_computer_off_macos() {
        let mac = desktop_trust_notice_for(true).stderr;
        let other = desktop_trust_notice_for(false).stderr;
        assert!(mac.contains("Waylode app on this Mac:"), "{mac}");
        assert!(other.contains("Waylode app on this computer:"), "{other}");
        assert!(!other.contains("Mac"), "{other}");
        for text in [&mac, &other] {
            assert!(text.contains("Trust and Open"), "{text}");
            assert!(text.contains("headless Linux build"), "{text}");
        }
        assert_eq!(desktop_trust_notice_for(false).code, 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_non_unicode_argument_is_a_usage_error_with_its_position_not_a_panic() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        let bad = OsString::from_vec(b"/srv/repos/caf\xe9".to_vec());
        let refused =
            utf8_arguments([OsString::from("trust"), bad.clone(), OsString::from("x")].into_iter());
        assert_eq!(refused, Err((2, bad)));
        assert_eq!(
            utf8_arguments(["trust", "--list"].map(OsString::from).into_iter()),
            Ok(vec!["trust".to_string(), "--list".to_string()])
        );
        assert_eq!(utf8_arguments(std::iter::empty()), Ok(Vec::new()));
    }

    #[test]
    fn tools_lists_every_tool_with_its_access() {
        let catalog = mcp::tools();
        let lines = tool_lines(&catalog);
        assert_eq!(lines.lines().count(), catalog.len());
        let status = lines
            .lines()
            .find(|l| l.starts_with("waylode_status "))
            .unwrap();
        assert!(status.contains(" read "), "{status}");
        let add = lines
            .lines()
            .find(|l| l.starts_with("waylode_add_task "))
            .unwrap();
        assert!(add.contains(" write "), "{add}");
    }

    #[test]
    fn binary_identity_detects_replacement_and_removal() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("waylode-mcp");
        std::fs::write(&bin, b"v1").unwrap();
        let id = BinaryIdentity::from_path(bin.clone()).unwrap();
        assert!(!id.changed_on_disk());

        // Atomic replace via temp + rename changes inode and/or size/mtime.
        let next = dir.path().join("waylode-mcp.next");
        std::fs::write(&next, b"v2-newer-binary").unwrap();
        std::fs::rename(&next, &bin).unwrap();
        assert!(id.changed_on_disk());

        std::fs::remove_file(&bin).unwrap();
        assert!(id.changed_on_disk());
    }

    #[derive(Clone, Default)]
    struct CaptureBuf(Arc<Mutex<Vec<u8>>>);

    impl io::Write for CaptureBuf {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn read_loop_retires_cleanly_at_request_boundary_when_binary_replaced_or_parent_gone() {
        let req = br#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}
{"jsonrpc":"2.0","id":2,"method":"tools/list"}
"#;
        let count = Arc::new(AtomicUsize::new(0));
        let count_check = Arc::clone(&count);
        let lifecycle = LifecycleGuard::with_check(Duration::from_millis(50), move || {
            let n = count_check.fetch_add(1, Ordering::AcqRel);
            if n >= 1 {
                Some(Stop::BinaryReplaced)
            } else {
                None
            }
        });
        let captured = CaptureBuf::default();
        let wire = Arc::new(Wire::to(captured.clone()));
        let watchlist = Arc::new(Watchlist::default());
        let in_flight = Arc::new(AtomicUsize::new(0));
        let mut era = Era::Legacy;
        let mut cursor = io::Cursor::new(&req[..]);
        let stop = read_loop(
            &mut cursor,
            &wire,
            &mut era,
            &watchlist,
            &in_flight,
            Duration::from_secs(5),
            &lifecycle,
        );
        assert_eq!(stop, Stop::BinaryReplaced);
        drain_in_flight(&in_flight, Duration::from_secs(5));
        let out = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
        assert_eq!(out.lines().count(), 1, "only first request answered: {out}");

        // Parent death also triggers clean Stop::ParentGone.
        let parent_gone =
            LifecycleGuard::with_check(Duration::from_millis(50), || Some(Stop::ParentGone));
        let mut empty = io::Cursor::new(&b""[..]);
        let stop2 = read_loop(
            &mut empty,
            &wire,
            &mut era,
            &watchlist,
            &in_flight,
            Duration::from_secs(5),
            &parent_gone,
        );
        assert_eq!(stop2, Stop::ParentGone);
    }

    #[test]
    fn host_input_retires_promptly_when_idle_and_eof_terminates() {
        let captured = CaptureBuf::default();
        let wire = Arc::new(Wire::to(captured));
        let (sender, receiver) = mpsc::sync_channel(2);
        let lifecycle =
            LifecycleGuard::with_check(Duration::from_millis(20), || Some(Stop::BinaryReplaced));
        let mut input = HostInput {
            receiver,
            buffered: io::Cursor::new(Vec::new()),
            wire: Arc::clone(&wire),
            lifecycle: lifecycle.clone(),
        };
        let mut buf = [0u8; 64];
        let err = input.read(&mut buf).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::ConnectionAborted);
        assert_eq!(lifecycle.take_retire(), Some(Stop::BinaryReplaced));

        // EOF chunk terminates immediately with Ok(0).
        let (eof_tx, eof_rx) = mpsc::sync_channel(2);
        eof_tx.send(Ok(Vec::new())).unwrap();
        let mut eof_input = HostInput {
            receiver: eof_rx,
            buffered: io::Cursor::new(Vec::new()),
            wire,
            lifecycle,
        };
        assert_eq!(eof_input.read(&mut buf).unwrap(), 0);
        drop(sender);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn os_event_waiter_wakes_immediately_on_parent_exit_binary_replace_and_wake_pipe() {
        // 1. Parent exit wakes OsEventWaiter immediately without any timer.
        let mut pipe_fds = [-1i32; 2];
        assert_eq!(unsafe { libc::pipe(pipe_fds.as_mut_ptr()) }, 0);
        let (read_fd, write_fd) = (pipe_fds[0], pipe_fds[1]);

        use waylode_lib::procguard::LockedSpawn as _;
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn_locked()
            .expect("spawn sleep child");
        let child_pid = child.id() as i32;

        let waiter = OsEventWaiter::new(read_fd, child_pid, None).expect("create OsEventWaiter");
        let started = Instant::now();
        let handle = std::thread::spawn(move || waiter.wait());

        std::thread::sleep(Duration::from_millis(25));
        let _ = child.kill();
        let _ = child.wait();

        let event = handle.join().unwrap().expect("waiter must return event");
        assert_eq!(event, OsWaitEvent::ParentGone);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "parent exit must wake immediately via kernel event"
        );

        // 2. Binary replacement on disk wakes OsEventWaiter immediately, while
        //    unrelated sibling writes in the same directory do not cause false retirement.
        let dir = tempfile::tempdir().unwrap();
        let bin_path = dir.path().join("waylode-mcp");
        std::fs::write(&bin_path, b"v1-binary").unwrap();
        let identity = BinaryIdentity::from_path(bin_path.clone()).unwrap();

        let waiter = OsEventWaiter::new(read_fd, 0, Some(identity)).expect("create binary waiter");
        let handle = std::thread::spawn(move || waiter.wait());

        std::thread::sleep(Duration::from_millis(25));
        // Unrelated sibling file write should be ignored by the waiter.
        std::fs::write(dir.path().join("unrelated.tmp"), b"noise").unwrap();
        std::thread::sleep(Duration::from_millis(25));
        assert!(
            !handle.is_finished(),
            "unrelated file write must not retire"
        );

        // Atomic rename replacement over the watched binary must wake immediately.
        let replacement = dir.path().join("waylode-mcp.new");
        std::fs::write(&replacement, b"v2-binary").unwrap();
        std::fs::rename(&replacement, &bin_path).unwrap();

        let event = handle.join().unwrap().expect("waiter must return event");
        assert_eq!(event, OsWaitEvent::BinaryReplaced);

        // 3. Wake pipe (used by Wire::mark_broken) wakes OsEventWaiter immediately.
        let waiter = OsEventWaiter::new(read_fd, 0, None).expect("create wake waiter");
        let wake_fd = waiter.wake_write_fd();
        let handle = std::thread::spawn(move || waiter.wait());

        std::thread::sleep(Duration::from_millis(20));
        let byte = [1u8];
        let _ = unsafe { libc::write(wake_fd, byte.as_ptr().cast(), 1) };
        let event = handle.join().unwrap().expect("waiter must return wake");
        assert_eq!(event, OsWaitEvent::WakePipe);

        unsafe {
            libc::close(read_fd);
            libc::close(write_fd);
        }
    }

    #[test]
    fn worker_pool_reuses_threads_enforces_max_in_flight_answers_inline_and_drains_on_eof() {
        // 1. Thread reuse across sequential/pipelined jobs + idle thread retirement.
        let pool = WorkerPool::new(4, Duration::from_millis(80));
        let completed = Arc::new(AtomicUsize::new(0));
        for _ in 0..20 {
            let done = Arc::clone(&completed);
            let (tx, rx) = mpsc::channel();
            pool.submit(Box::new(move || {
                done.fetch_add(1, Ordering::AcqRel);
                let _ = tx.send(());
            }))
            .unwrap();
            rx.recv_timeout(Duration::from_secs(2)).unwrap();
        }
        assert_eq!(completed.load(Ordering::Acquire), 20);
        let (_total, _idle, spawned) = pool.stats();
        assert!(
            spawned <= 4,
            "worker pool must reuse warm threads across requests (spawned={spawned})"
        );
        // Idle worker threads retire automatically after idle_timeout.
        let retired = std::time::Instant::now();
        while pool.stats().0 > 0 && retired.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            pool.stats().0,
            0,
            "idle worker threads must retire after idle_timeout"
        );
        pool.shutdown();

        // 2. Inline ping & tools/list execution spawns zero worker threads.
        let inline_pool = WorkerPool::new(MAX_IN_FLIGHT, Duration::from_secs(5));
        let reqs = br#"{"jsonrpc":"2.0","id":1,"method":"ping"}
{"jsonrpc":"2.0","id":2,"method":"tools/list"}
{"jsonrpc":"2.0","id":3,"method":"ping"}
"#;
        let captured = CaptureBuf::default();
        let wire = Arc::new(Wire::to(captured.clone()));
        let watchlist = Arc::new(Watchlist::default());
        let in_flight = Arc::new(AtomicUsize::new(0));
        let mut era = Era::Legacy;
        let lifecycle = LifecycleGuard::with_check(Duration::from_secs(60), || None);
        let mut cursor = io::Cursor::new(&reqs[..]);
        let stop = read_loop_with_pool(
            &mut cursor,
            &wire,
            &mut era,
            &watchlist,
            &in_flight,
            Duration::from_secs(5),
            &lifecycle,
            &inline_pool,
        );
        assert_eq!(stop, Stop::EndOfInput);
        assert_eq!(
            inline_pool.stats().2,
            0,
            "ping and tools/list must be answered inline without spawning pool threads"
        );
        let out = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
        assert_eq!(
            out.lines().count(),
            3,
            "all three inline responses written: {out}"
        );
        inline_pool.shutdown();

        // 3. MAX_IN_FLIGHT backpressure + clean drain on stdin EOF.
        let bounded_pool = WorkerPool::new(MAX_IN_FLIGHT, Duration::from_secs(5));
        let saturated_in_flight = Arc::new(AtomicUsize::new(MAX_IN_FLIGHT));
        let busy_req = br#"{"jsonrpc":"2.0","id":99,"method":"resources/list"}
"#;
        let busy_out = CaptureBuf::default();
        let busy_wire = Arc::new(Wire::to(busy_out.clone()));
        let mut cursor = io::Cursor::new(&busy_req[..]);
        let stop = read_loop_with_pool(
            &mut cursor,
            &busy_wire,
            &mut era,
            &watchlist,
            &saturated_in_flight,
            Duration::from_secs(5),
            &lifecycle,
            &bounded_pool,
        );
        assert_eq!(stop, Stop::EndOfInput);
        let resp_str = String::from_utf8(busy_out.0.lock().unwrap().clone()).unwrap();
        let resp: Value = serde_json::from_str(resp_str.trim()).unwrap();
        assert_eq!(
            resp["error"]["code"],
            json!(-32603),
            "requests beyond MAX_IN_FLIGHT must be rejected with busy error: {resp}"
        );
        assert_eq!(resp["error"]["data"]["maxInFlight"], json!(MAX_IN_FLIGHT));
        bounded_pool.shutdown();
    }
}
